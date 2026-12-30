//! A windowing shell for Iced, on top of [`winit`].
//!
//! ![The native path of the Iced ecosystem](https://github.com/iced-rs/iced/blob/0525d76ff94e828b7b21634fa94a747022001c83/docs/graphs/native.png?raw=true)
//!
//! `iced_winit` offers some convenient abstractions on top of [`iced_runtime`]
//! to quickstart development when using [`winit`].
//!
//! It exposes a renderer-agnostic [`Program`] trait that can be implemented
//! and then run with a simple call. The use of this trait is optional.
//!
//! Additionally, a [`conversion`] module is available for users that decide to
//! implement a custom event loop.
//!
//! [`iced_runtime`]: https://github.com/iced-rs/iced/tree/0.14/runtime
//! [`winit`]: https://github.com/rust-windowing/winit
//! [`conversion`]: crate::conversion
#![doc(
    html_logo_url = "https://raw.githubusercontent.com/iced-rs/iced/9ab6923e943f784985e9ef9ca28b10278297225d/docs/logo.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]
pub use iced_debug as debug;
pub use iced_program as program;
pub use program::core;
pub use program::graphics;
pub use program::runtime;
pub use runtime::futures;
pub use winit;

pub mod clipboard;
pub mod conversion;

/// Frost opt-in native key ownership boundary; see FROST_PATCH.md.
pub mod native_events;
pub mod ime_control;
pub mod presentation_observer;
pub mod redraw_control;
#[cfg(target_os = "linux")]
mod renderer_policy;
#[cfg(target_os = "linux")]
pub use renderer_policy::enable_local_software_fallback;
mod error;
mod event_budget;
#[cfg(all(feature = "linux-theme-detection", target_os = "linux"))]
mod linux_theme;
mod pointer_batch;
mod proxy;
mod surface_recovery;
mod window;

pub use clipboard::Clipboard;
pub use error::Error;
pub use proxy::Proxy;

use crate::core::mouse;
use crate::core::renderer;
use crate::core::theme;
use crate::core::time::Instant;
use crate::core::widget::operation;
use crate::core::{Point, Size};
use crate::futures::futures::channel::mpsc;
use crate::futures::futures::channel::oneshot;
use crate::futures::futures::task;
use crate::futures::futures::{Future, StreamExt};
use crate::futures::subscription;
use crate::futures::{Executor, Runtime};
use crate::graphics::{Compositor, Shell, compositor};
use crate::runtime::image;
use crate::runtime::system;
use crate::runtime::user_interface::{self, UserInterface};
use crate::runtime::{Action, Task};

use program::Program;
use window::WindowManager;

use rustc_hash::FxHashMap;
use std::borrow::Cow;
use std::mem::ManuallyDrop;
use std::slice;
use std::sync::Arc;

/// Runs a [`Program`] with the provided settings.
pub fn run<P>(program: P) -> Result<(), Error>
where
    P: Program + 'static,
    P::Theme: theme::Base,
{
    use winit::event_loop::EventLoop;

    let boot_span = debug::boot();
    let settings = program.settings();
    let window_settings = program.window();

    let event_loop = EventLoop::with_user_event()
        .build()
        .expect("Create event loop");

    let graphics_settings = settings.clone().into();
    let display_handle = event_loop.owned_display_handle();

    let (proxy, worker) = Proxy::new(event_loop.create_proxy());

    #[cfg(feature = "debug")]
    {
        let proxy = proxy.clone();

        debug::on_hotpatch(move || {
            proxy.send_action(Action::Reload);
        });
    }

    let mut runtime = {
        let executor =
            P::Executor::new().map_err(Error::ExecutorCreationFailed)?;
        executor.spawn(worker);

        Runtime::new(executor, proxy.clone())
    };

    let (program, task) = runtime.enter(|| program::Instance::new(program));
    let is_daemon = window_settings.is_none();

    let task = if let Some(window_settings) = window_settings {
        let mut task = Some(task);

        let (_id, open) = runtime::window::open(window_settings);

        open.then(move |_| task.take().unwrap_or_else(Task::none))
    } else {
        task
    };

    if let Some(stream) = runtime::task::into_stream(task) {
        runtime.run(stream);
    }

    runtime.track(subscription::into_recipes(
        runtime.enter(|| program.subscription().map(Action::Output)),
    ));

    let (event_sender, event_receiver) = mpsc::unbounded();
    let (control_sender, control_receiver) = control_channel();
    let (system_theme_sender, system_theme_receiver) = oneshot::channel();

    let instance = Box::pin(run_instance::<P>(
        program,
        runtime,
        proxy.clone(),
        event_receiver,
        control_sender,
        display_handle,
        is_daemon,
        graphics_settings,
        settings.fonts,
        system_theme_receiver,
    ));

    let context = task::Context::from_waker(task::noop_waker_ref());

    struct Runner<Message: 'static, F> {
        instance: std::pin::Pin<Box<F>>,
        context: task::Context<'static>,
        id: Option<String>,
        sender: mpsc::UnboundedSender<Event<proxy::Event<Message>>>,
        native_budget: event_budget::Budget,
        fault_notified: bool,
        fault_buttons: event_budget::Budget,
        fault_pointer: event_budget::Budget,
        fault_paint: event_budget::Budget,
        native_windows: std::collections::HashSet<winit::window::WindowId>,
        lifecycle: [event_budget::WakeFlag; 3],
        receiver: ControlReceiver,
        error: Option<Error>,
        system_theme: Option<oneshot::Sender<theme::Mode>>,

        #[cfg(target_arch = "wasm32")]
        canvas: Option<web_sys::HtmlCanvasElement>,
    }

    let runner = Runner {
        instance,
        context,
        id: settings.id,
        sender: event_sender,
        native_budget: event_budget::Budget::default(),
        fault_notified: false,
        fault_buttons: event_budget::Budget::with_limits(32, 64 * 1024),
        fault_pointer: event_budget::Budget::with_limits(128, 128 * 1024),
        fault_paint: event_budget::Budget::with_limits(64, 128 * 1024),
        native_windows: std::collections::HashSet::new(),
        lifecycle: std::array::from_fn(|_| event_budget::WakeFlag::default()),
        receiver: control_receiver,
        error: None,
        system_theme: Some(system_theme_sender),

        #[cfg(target_arch = "wasm32")]
        canvas: None,
    };

    boot_span.finish();

    impl<Message, F> winit::application::ApplicationHandler<proxy::Event<Message>>
        for Runner<Message, F>
    where
        F: Future<Output = ()>,
    {
        fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
            if let Some(sender) = self.system_theme.take() {
                let _ = sender.send(
                    event_loop
                        .system_theme()
                        .map(conversion::theme_mode)
                        .unwrap_or_default(),
                );
            }
        }

        fn new_events(
            &mut self,
            event_loop: &winit::event_loop::ActiveEventLoop,
            cause: winit::event::StartCause,
        ) {
            self.process_event(
                event_loop,
                Event::EventLoopAwakened(winit::event::Event::NewEvents(cause)),
            );
        }

        fn window_event(
            &mut self,
            event_loop: &winit::event_loop::ActiveEventLoop,
            window_id: winit::window::WindowId,
            event: winit::event::WindowEvent,
        ) {
            if matches!(&event, winit::event::WindowEvent::Destroyed) {
                let _ = self.native_windows.remove(&window_id);
            }
            #[cfg(target_os = "windows")]
            let is_move_or_resize = matches!(
                event,
                winit::event::WindowEvent::Resized(_)
                    | winit::event::WindowEvent::Moved(_)
            );

            self.process_event(
                event_loop,
                Event::EventLoopAwakened(winit::event::Event::WindowEvent { window_id, event }),
            );

            // TODO: Remove when unnecessary
            // On Windows, we emulate an `AboutToWait` event after every `Resized` event
            // since the event loop does not resume during resize interaction.
            // More details: https://github.com/rust-windowing/winit/issues/3272
            #[cfg(target_os = "windows")]
            {
                if is_move_or_resize {
                    self.process_event(
                        event_loop,
                        Event::EventLoopAwakened(winit::event::Event::AboutToWait),
                    );
                }
            }
        }

        fn user_event(
            &mut self,
            event_loop: &winit::event_loop::ActiveEventLoop,
            action: proxy::Event<Message>,
        ) {
            self.process_event(
                event_loop,
                Event::EventLoopAwakened(winit::event::Event::UserEvent(action)),
            );
        }

        fn about_to_wait(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
            self.process_event(
                event_loop,
                Event::EventLoopAwakened(winit::event::Event::AboutToWait),
            );
        }
    }

    impl<Message, F> Runner<Message, F>
    where
        F: Future<Output = ()>,
    {
        fn process_event(
            &mut self,
            event_loop: &winit::event_loop::ActiveEventLoop,
            mut event: Event<proxy::Event<Message>>,
        ) {
            if event_loop.exiting() {
                return;
            }

            let event = match &mut event {
                Event::EventLoopAwakened(winit::event::Event::WindowEvent {
                    event: native,
                    ..
                }) => {
                    let budget = if subscription::Event::input_overloaded() {
                        use winit::event::WindowEvent;
                        // Terminal-producing input is already explicitly rejected.
                        // Keyboard floods cannot consume the independent fault
                        // page's pointer/button/paint admission reservations.
                        match native {
                            WindowEvent::MouseInput { .. } => Some(&self.fault_buttons),
                            WindowEvent::CursorMoved { .. } | WindowEvent::CursorEntered { .. }
                                | WindowEvent::CursorLeft { .. } | WindowEvent::Touch(_) => Some(&self.fault_pointer),
                            WindowEvent::RedrawRequested | WindowEvent::NativeFramePresented { .. }
                                | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }
                                | WindowEvent::Focused(_) | WindowEvent::Occluded(_)
                                | WindowEvent::Destroyed | WindowEvent::CloseRequested => Some(&self.fault_paint),
                            _ => None,
                        }
                    } else { Some(&self.native_budget) };
                    match budget.and_then(|budget| budget.admit(event_budget::window_event_bytes(native))) {
                        Some(lease) => Some(Event::Admitted {
                            event: Box::new(event),
                            lease,
                        }),
                        None => {
                            subscription::Event::report_input_overload();
                            None
                        }
                    }
                }
                Event::EventLoopAwakened(winit::event::Event::NewEvents(cause)) => {
                    let slot = match cause {
                        winit::event::StartCause::Init => Some(0),
                        winit::event::StartCause::ResumeTimeReached { .. } => Some(1),
                        _ => None, // These notifications have no run_instance action.
                    };
                    slot.and_then(|slot| self.lifecycle[slot].claim())
                        .map(|lease| Event::Coalesced {
                            event: Box::new(event),
                            lease,
                        })
                }
                Event::EventLoopAwakened(winit::event::Event::AboutToWait) => {
                    self.lifecycle[2].claim().map(|lease| Event::Coalesced {
                        event: Box::new(event),
                        lease,
                    })
                }
                _ => Some(event),
            };
            if let Some(event) = event {
                self.sender.start_send(event).expect("Send event");
            }
            if subscription::Event::input_overloaded() && !self.fault_notified {
                self.fault_notified = true;
                self.sender.start_send(Event::InputFault).expect("Send fault control");
            }
            // Even rejected input must poll the consumer so the fault can be shown.

            loop {
                let poll = self.instance.as_mut().poll(&mut self.context);

                match poll {
                    task::Poll::Pending => match self.receiver.try_next() {
                        Ok(Some(control)) => match control {
                            Control::ChangeFlow(flow) => {
                                use winit::event_loop::ControlFlow;

                                match (event_loop.control_flow(), flow) {
                                    (
                                        ControlFlow::WaitUntil(current),
                                        ControlFlow::WaitUntil(new),
                                    ) if current < new => {}
                                    (ControlFlow::WaitUntil(target), ControlFlow::Wait)
                                        if target > Instant::now() => {}
                                    _ => {
                                        event_loop.set_control_flow(flow);
                                    }
                                }
                            }
                            Control::CreateWindow {
                                id,
                                settings,
                                title,
                                scale_factor,
                                monitor,
                                on_open,
                            } => {
                                if self.native_windows.len() >= 32 {
                                    subscription::Event::report_input_overload();
                                    drop(on_open);
                                    continue;
                                }
                                let exit_on_close_request =
                                    settings.exit_on_close_request;

                                let visible = settings.visible;

                                #[cfg(target_arch = "wasm32")]
                                let target =
                                    settings.platform_specific.target.clone();

                                let window_attributes =
                                    conversion::window_attributes(
                                        settings,
                                        &title,
                                        scale_factor,
                                        monitor
                                            .or(event_loop.primary_monitor()),
                                        self.id.clone(),
                                    )
                                    .with_visible(false);

                                #[cfg(target_arch = "wasm32")]
                                let window_attributes = {
                                    use winit::platform::web::WindowAttributesExtWebSys;
                                    window_attributes
                                        .with_canvas(self.canvas.take())
                                };

                                log::info!(
                                    "Window attributes for id `{id:#?}`: {window_attributes:#?}"
                                );

                                // On macOS, the `position` in `WindowAttributes` represents the "inner"
                                // position of the window; while on other platforms it's the "outer" position.
                                // We fix the inconsistency on macOS by positioning the window after creation.
                                #[cfg(target_os = "macos")]
                                let mut window_attributes = window_attributes;

                                #[cfg(target_os = "macos")]
                                let position =
                                    window_attributes.position.take();

                                let window = event_loop
                                    .create_window(window_attributes)
                                    .expect("Create window");
                                let _ = self.native_windows.insert(window.id());

                                #[cfg(target_os = "macos")]
                                if let Some(position) = position {
                                    window.set_outer_position(position);
                                }

                                #[cfg(target_arch = "wasm32")]
                                {
                                    use winit::platform::web::WindowExtWebSys;

                                    let canvas = window
                                        .canvas()
                                        .expect("Get window canvas");

                                    let _ = canvas.set_attribute(
                                        "style",
                                        "display: block; width: 100%; height: 100%",
                                    );

                                    let window = web_sys::window().unwrap();
                                    let document = window.document().unwrap();
                                    let body = document.body().unwrap();

                                    let target = target.and_then(|target| {
                                        body.query_selector(&format!(
                                            "#{target}"
                                        ))
                                        .ok()
                                        .unwrap_or(None)
                                    });

                                    match target {
                                        Some(node) => {
                                            let _ = node.replace_with_with_node_1(&canvas).expect(
                                                &format!("Could not replace #{}", node.id()),
                                            );
                                        }
                                        None => {
                                            let _ = body
                                                .append_child(&canvas)
                                                .expect("Append canvas to HTML body");
                                        }
                                    };
                                }

                                self.process_event(
                                    event_loop,
                                    Event::WindowCreated {
                                        id,
                                        window: Arc::new(window),
                                        exit_on_close_request,
                                        make_visible: visible,
                                        on_open,
                                    },
                                );
                            }
                            Control::Exit => {
                                self.process_event(event_loop, Event::Exit);
                                event_loop.exit();
                                break;
                            }
                            Control::Crash(error) => {
                                self.error = Some(error);
                                event_loop.exit();
                            }
                            Control::SetAutomaticWindowTabbing(_enabled) => {
                                #[cfg(target_os = "macos")]
                                {
                                    use winit::platform::macos::ActiveEventLoopExtMacOS;
                                    event_loop.set_allows_automatic_window_tabbing(_enabled);
                                }
                            }
                        },
                        _ => {
                            break;
                        }
                    },
                    task::Poll::Ready(_) => {
                        event_loop.exit();
                        break;
                    }
                };
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut runner = runner;
        let _ = event_loop.run_app(&mut runner);

        runner.error.map(Err).unwrap_or(Ok(()))
    }

    #[cfg(target_arch = "wasm32")]
    {
        use winit::platform::web::EventLoopExtWebSys;
        let _ = event_loop.spawn_app(runner);

        Ok(())
    }
}

#[derive(Debug)]
enum Event<Message: 'static> {
    // A dedicated once-only notification, independent of data/idle capacity.
    InputFault,
    Coalesced {
        event: Box<Event<Message>>,
        lease: event_budget::WakeLease,
    },
    Admitted {
        event: Box<Event<Message>>,
        lease: event_budget::Lease,
    },
    WindowCreated {
        id: window::Id,
        window: Arc<winit::window::Window>,
        exit_on_close_request: bool,
        make_visible: bool,
        on_open: oneshot::Sender<window::Id>,
    },
    EventLoopAwakened(winit::event::Event<Message>),
    Exit,
}

#[derive(Debug)]
enum Control {
    ChangeFlow(winit::event_loop::ControlFlow),
    Exit,
    Crash(Error),
    CreateWindow {
        id: window::Id,
        settings: window::Settings,
        title: String,
        monitor: Option<winit::monitor::MonitorHandle>,
        on_open: oneshot::Sender<window::Id>,
        scale_factor: f32,
    },
    SetAutomaticWindowTabbing(bool),
}

// The control plane never waits behind data-plane admission. State notifications
// coalesce; ordered window creation is bounded; Exit/Crash have reserved slots.
#[derive(Default)]
struct ControlQueue {
    ordered: std::collections::VecDeque<Control>,
    title_bytes: usize,
    flow: Option<winit::event_loop::ControlFlow>,
    tabbing: Option<bool>,
    exit: bool,
    crash: Option<Error>,
}
struct ControlSender(Arc<std::sync::Mutex<ControlQueue>>);
struct ControlReceiver(Arc<std::sync::Mutex<ControlQueue>>);
fn control_channel() -> (ControlSender, ControlReceiver) {
    let queue = Arc::new(std::sync::Mutex::new(ControlQueue::default()));
    (ControlSender(queue.clone()), ControlReceiver(queue))
}
impl ControlSender {
    fn start_send(&mut self, control: Control) -> Result<(), &'static str> {
        let mut queue = self.0.lock().expect("control queue poisoned");
        match control {
            Control::Exit => queue.exit = true,
            Control::Crash(error) => { if queue.crash.is_none() { queue.crash = Some(error); } }
            Control::ChangeFlow(flow) => {
                use winit::event_loop::ControlFlow;
                queue.flow = Some(match (queue.flow.take(), flow) {
                    (Some(ControlFlow::WaitUntil(a)), ControlFlow::WaitUntil(b)) => ControlFlow::WaitUntil(a.min(b)),
                    (Some(ControlFlow::WaitUntil(a)), ControlFlow::Wait) if a > Instant::now() => ControlFlow::WaitUntil(a),
                    (_, flow) => flow,
                });
            }
            Control::SetAutomaticWindowTabbing(enabled) => queue.tabbing = Some(enabled),
            control @ Control::CreateWindow { .. } => {
                let Control::CreateWindow { ref title, .. } = control else { unreachable!() };
                let bytes = title.capacity();
                if queue.ordered.len() >= 32 || bytes > 1024 * 1024 - queue.title_bytes {
                    subscription::Event::report_input_overload();
                    // Dropping on_open resolves cancellation; no hidden window is created.
                } else {
                    queue.title_bytes += bytes;
                    queue.ordered.push_back(control);
                }
            }
        }
        Ok(())
    }
}
impl ControlReceiver {
    fn try_next(&mut self) -> Result<Option<Control>, ()> {
        let mut queue = self.0.lock().expect("control queue poisoned");
        if let Some(error) = queue.crash.take() { return Ok(Some(Control::Crash(error))); }
        if std::mem::take(&mut queue.exit) { return Ok(Some(Control::Exit)); }
        if let Some(control) = queue.ordered.pop_front() {
            if let Control::CreateWindow { ref title, .. } = control { queue.title_bytes -= title.capacity(); }
            return Ok(Some(control));
        }
        if let Some(enabled) = queue.tabbing.take() { return Ok(Some(Control::SetAutomaticWindowTabbing(enabled))); }
        if let Some(flow) = queue.flow.take() { return Ok(Some(Control::ChangeFlow(flow))); }
        Err(())
    }
}

type QueuedEvent = (
    window::Id,
    core::Event,
    Option<crate::futures::event::KeyboardMetadata>,
    Option<mouse::Cursor>,
);

async fn compositor_for_window<C: Compositor>(
    settings: graphics::Settings,
    display: winit::event_loop::OwnedDisplayHandle,
    window: Arc<winit::window::Window>,
    shell: Shell,
    _previous: Option<compositor::Information>,
) -> Result<C, graphics::Error> {
    #[cfg(all(target_os = "linux", feature = "x11"))]
    {
        use winit::platform::x11::WindowExtX11;
        if renderer_policy::enabled()
            && window.native_x11_surface().is_some()
            && !window.is_xwayland()
        {
            // Rebuilding a device keeps Iced's geometry caches. Never change
            // between the primary and secondary renderer under those caches.
            if let Some(previous) = _previous {
                let backend = renderer_policy::recovery_backend(&previous.backend, &previous.adapter);
                return C::with_backend(settings, display, window, shell, backend).await;
            }
            let primary = C::new(settings, display.clone(), window.clone(), shell.clone()).await?;
            let selected = primary.information();
            if renderer_policy::llvmpipe(&selected.backend, &selected.adapter) {
                match C::with_backend(settings, display, window, shell, Some(renderer_policy::PROBE)).await {
                    Ok(software) => {
                        log::info!("Using tiny-skia for local X11 llvmpipe OpenGL");
                        return Ok(software);
                    }
                    Err(error) => log::warn!("Keeping llvmpipe OpenGL: {error}"),
                }
            }
            return Ok(primary);
        }
    }
    C::new(settings, display, window, shell).await
}

async fn run_instance<P>(
    mut program: program::Instance<P>,
    mut runtime: Runtime<P::Executor, Proxy<P::Message>, Action<P::Message>>,
    proxy: Proxy<P::Message>,
    mut event_receiver: mpsc::UnboundedReceiver<Event<proxy::Event<P::Message>>>,
    mut control_sender: ControlSender,
    display_handle: winit::event_loop::OwnedDisplayHandle,
    is_daemon: bool,
    graphics_settings: graphics::Settings,
    default_fonts: Vec<Cow<'static, [u8]>>,
    mut _system_theme: oneshot::Receiver<theme::Mode>,
) where
    P: Program + 'static,
    P::Theme: theme::Base,
{
    use winit::event;
    use winit::event_loop::ControlFlow;

    let mut window_manager = WindowManager::new();
    let mut is_window_opening = !is_daemon;

    let mut compositor = None;
    let mut events = Vec::new();
    let mut messages = Vec::new();
    let mut proxy_leases = Vec::new();
    let mut force_refresh = false;
    let mut wake_ack_pending = false;
    let mut fault_displayed = false;
    let mut native_leases = Vec::new();

    let mut ui_caches = FxHashMap::default();
    let mut user_interfaces: ManuallyDrop<FxHashMap<
        window::Id,
        UserInterface<'_, P::Message, P::Theme, P::Renderer>,
    >> = ManuallyDrop::new(FxHashMap::default());
    let mut deferred_interfaces = None;
    let mut clipboard = Clipboard::unconnected();

    #[cfg(all(feature = "linux-theme-detection", target_os = "linux"))]
    let mut system_theme = {
        let (startup, initial) = std::sync::mpsc::channel();
        runtime.run(
            linux_theme::watch(startup)
                .map(|mode| Action::System(system::Action::NotifyTheme(mode)))
                .boxed(),
        );

        initial
            .recv_timeout(std::time::Duration::from_millis(200))
            .unwrap_or_default()
    };

    #[cfg(not(all(feature = "linux-theme-detection", target_os = "linux")))]
    let mut system_theme =
        _system_theme.try_recv().ok().flatten().unwrap_or_default();

    log::info!("System theme: {system_theme:?}");

    // One local turn, not an ingress queue: fault-page pointer interactions
    // must reach UserInterface::update even when X11 never becomes idle.
    let mut fault_interaction_pending = false;
    'next_event: loop {
        // Service the preceding admitted fault pointer before receiving more
        // native traffic. Reuse the normal update path, not a synthetic click.
        let event = if std::mem::take(&mut fault_interaction_pending) {
            Some(Event::EventLoopAwakened(winit::event::Event::AboutToWait))
        } else {
            match event_receiver.try_recv() {
                Ok(event) => Some(event),
                Err(mpsc::TryRecvError::Empty) => event_receiver.next().await,
                Err(mpsc::TryRecvError::Closed) => None,
            }
        };

        let Some(event) = event else {
            break;
        };

        let event = match event {
            Event::Admitted { event, lease } => {
                native_leases.push(lease);
                *event
            }
            Event::Coalesced { event, lease } => {
                drop(lease);
                *event
            }
            event => event,
        };
        if let Event::EventLoopAwakened(winit::event::Event::WindowEvent {
            event, ..
        }) = &event
        {
            fault_interaction_pending = event_budget::fault_interaction_needs_flush(
                subscription::Event::input_overloaded(),
                event,
            );
        }
        // Fault rendering must not depend on AboutToWait: a continuously busy
        // native source can delay idle callbacks. Rebuild before processing the
        // next admitted event, including a queued redraw or pointer event.
        if subscription::Event::input_overloaded() && !fault_displayed {
            let previous_interfaces = ManuallyDrop::into_inner(user_interfaces);
            let cached_interfaces: FxHashMap<_, _> =
                deferred_interfaces.take().unwrap_or_else(|| {
                    previous_interfaces
                        .into_iter()
                        .map(|(id, ui)| (id, ui.into_cache()))
                        .collect()
                });
            user_interfaces = ManuallyDrop::new(build_user_interfaces(
                &program,
                &mut window_manager,
                cached_interfaces,
            ));
            fault_displayed = true;
            for (_, window) in window_manager.iter_mut() {
                window.raw.request_redraw();
            }
        }
        match event {
            Event::InputFault => {},
            Event::Coalesced { .. } => unreachable!("lifecycle envelope nested"),
            Event::Admitted { .. } => unreachable!("native envelope nested"),
            Event::WindowCreated {
                id,
                window,
                exit_on_close_request,
                make_visible,
                on_open,
            } => {
                restore_deferred_interfaces(
                    &program,
                    &mut window_manager,
                    &mut user_interfaces,
                    &mut deferred_interfaces,
                );
                if compositor.is_none() {
                    let (compositor_sender, compositor_receiver) =
                        oneshot::channel();

                    let create_compositor = {
                        let window = window.clone();
                        let display_handle = display_handle.clone();
                        let proxy = proxy.clone();
                        let default_fonts = default_fonts.clone();

                        async move {
                            let shell = Shell::new(proxy.clone());

                            let mut compositor =
                                compositor_for_window::<<P::Renderer as compositor::Default>::Compositor>(
                                    graphics_settings,
                                    display_handle,
                                    window,
                                    shell,
                                    None,
                                ).await;

                            if let Ok(compositor) = &mut compositor {
                                for font in default_fonts {
                                    compositor.load_font(font.clone());
                                }
                            }

                            compositor_sender
                                .send(compositor)
                                .ok()
                                .expect("Send compositor");

                            // HACK! Send a proxy event on completion to trigger
                            // a runtime re-poll
                            // TODO: Send compositor through proxy (?)
                            {
                                let (sender, _receiver) = oneshot::channel();

                                proxy.send_action(Action::Window(
                                    runtime::window::Action::GetLatest(sender),
                                ));
                            }
                        }
                    };

                    #[cfg(target_arch = "wasm32")]
                    wasm_bindgen_futures::spawn_local(create_compositor);

                    #[cfg(not(target_arch = "wasm32"))]
                    runtime.block_on(create_compositor);

                    match compositor_receiver
                        .await
                        .expect("Wait for compositor")
                    {
                        Ok(new_compositor) => {
                            compositor = Some(new_compositor);
                        }
                        Err(error) => {
                            let _ = control_sender
                                .start_send(Control::Crash(error.into()));
                            continue;
                        }
                    }
                }

                let window_theme = window
                    .theme()
                    .map(conversion::theme_mode)
                    .unwrap_or_default();

                if system_theme != window_theme {
                    system_theme = window_theme;

                    runtime.broadcast(subscription::Event::SystemThemeChanged(window_theme));
                }

                let is_first = window_manager.is_empty();
                let window = window_manager.insert(
                    id,
                    window,
                    &program,
                    compositor
                        .as_mut()
                        .expect("Compositor must be initialized"),
                    exit_on_close_request,
                    system_theme,
                );

                window
                    .raw
                    .set_theme(conversion::window_theme(window.state.theme_mode()));

                debug::theme_changed(|| {
                    if is_first {
                        theme::Base::palette(window.state.theme())
                    } else {
                        None
                    }
                });

                let logical_size = window.state.logical_size();

                let _ = user_interfaces.insert(
                    id,
                    build_user_interface(
                        &program,
                        user_interface::Cache::default(),
                        &mut window.renderer,
                        logical_size,
                        id,
                    ),
                );
                let _ = ui_caches.insert(id, user_interface::Cache::default());

                if make_visible {
                    window.raw.set_visible(true);
                }

                events.push((
                    id,
                    core::Event::Window(window::Event::Opened {
                        position: window.position(),
                        size: window.logical_size(),
                    }),
                    None,
                    None,
                ));

                if clipboard.window_id().is_none() {
                    clipboard = Clipboard::connect(window.raw.clone());
                }

                let _ = on_open.send(id);
                is_window_opening = false;
            }
            Event::EventLoopAwakened(event) => {
                match event {
                    event::Event::NewEvents(event::StartCause::Init) => {
                        for (_id, window) in window_manager.iter_mut() {
                            window.raw.request_redraw();
                        }
                    }
                    event::Event::NewEvents(event::StartCause::ResumeTimeReached { .. }) => {
                        let now = Instant::now();

                        for (_id, window) in window_manager.iter_mut() {
                            if window.pending_update.take_due(now) {
                                window.raw.request_redraw();
                            }
                            if window.terminal_output.as_mut().is_some_and(|output| output.take_due(now)) {
                                window.raw.request_redraw();
                            }
                            if let Some(redraw_at) = window.redraw_at
                                && redraw_at <= now
                            {
                                window.raw.request_redraw();
                                window.redraw_at = None;
                            }
                        }

                        if let Some(redraw_at) = window_manager.redraw_at() {
                            let _ = control_sender
                                .start_send(Control::ChangeFlow(ControlFlow::WaitUntil(redraw_at)));
                        } else {
                            let _ =
                                control_sender.start_send(Control::ChangeFlow(ControlFlow::Wait));
                        }
                    }
                    event::Event::UserEvent(proxy_event) => {
                        let action = match proxy_event {
                            proxy::Event::Action { action, lease } => {
                                if matches!(&action, Action::Output(_)) {
                                }
                                proxy_leases.push(lease);
                                action
                            }
                            proxy::Event::Wake => {
                                wake_ack_pending = true;
                                for (_, window) in window_manager.iter_mut() {
                                    window.raw.request_redraw();
                                }
                                continue;
                            }
                            proxy::Event::Exit => Action::Exit,
                        };
                        if !matches!(&action, Action::Output(_)) {
                            restore_deferred_interfaces(
                                &program,
                                &mut window_manager,
                                &mut user_interfaces,
                                &mut deferred_interfaces,
                            );
                        }
                        run_action(
                            action,
                            &program,
                            &mut runtime,
                            &mut compositor,
                            &mut events,
                            &mut messages,
                            &mut clipboard,
                            &mut control_sender,
                            &mut user_interfaces,
                            &mut window_manager,
                            &mut ui_caches,
                            &mut is_window_opening,
                            &mut system_theme,
                        );
                    }
                    event::Event::WindowEvent {
                        window_id: id,
                        event: event::WindowEvent::RedrawRequested,
                        ..
                    } => {
                        let Some(mut current_compositor) = compositor.as_mut()
                        else {
                            continue;
                        };

                        let Some((id, mut window)) =
                            window_manager.get_mut_alias(id)
                        else {
                            continue;
                        };

                        // X11 updates its monitor cache after dispatching Moved.
                        let _ = window.refresh_output_monitor();
                        let physical_size = window.state.physical_size();
                        let mut logical_size = window.state.logical_size();

                        // Avoid presenting the old grid before delivering its
                        // resize. On expensive surfaces also let input and
                        // already queued PTY output reach the normal update
                        // path before spending a frame on stale text.
                        let resizing = window.surface_version != window.state.surface_version();
                        let slow = window.terminal_output.is_some();
                        let waiting = (resizing || slow)
                            && physical_size.width > 0 && physical_size.height > 0
                            && !subscription::Event::input_overloaded()
                            && (!messages.is_empty()
                                || redraw_control::has_pending_window_update(id, slow, &events));
                        if window.pending_update.defer(Instant::now(), waiting) {
                            redraw_control::trace_stage(id, "defer");
                            continue;
                        }

                        if let Some(deadline) = window.surface_recovery.waiting_until(Instant::now()) {
                            window.request_redraw(window::RedrawRequest::At(deadline));
                            continue;
                        }

                        if window.raw.defer_native_frame() {
                            // Native remapping or publication feedback will
                            // wake the deferred draw.
                            continue;
                        }

                        if physical_size.width == 0 || physical_size.height == 0
                        {
                            continue;
                        }

                        if let Some(caches) = deferred_interfaces.take() {
                            user_interfaces = ManuallyDrop::new(
                                build_user_interfaces(&program, &mut window_manager, caches),
                            );
                            window = window_manager.get_mut(id).expect("Redraw window");
                            logical_size = window.state.logical_size();
                        }

                        // Window was resized between redraws
                        if window.surface_version
                            != window.state.surface_version()
                        {
                            let ui = user_interfaces
                                .remove(&id)
                                .expect("Remove user interface");

                            let layout_span = debug::layout(id);
                            let _ = user_interfaces
                                .insert(id, ui.relayout(logical_size, &mut window.renderer));
                            layout_span.finish();

                            window.reconfigure_surface(
                                current_compositor,
                                physical_size.width,
                                physical_size.height,
                            );

                            window.surface_version =
                                window.state.surface_version();
                        }

                        let redraw_event =
                            core::Event::Window(window::Event::RedrawRequested(Instant::now()));

                        let cursor = window.state.cursor();

                        let mut interface = user_interfaces
                            .get_mut(&id)
                            .expect("Get user interface");

                        let interact_span = debug::interact(id);
                        let mut redraw_count = 0;

                        let state = loop {
                            let message_count = messages.len();
                            let (state, _) = interface.update(
                                slice::from_ref(&redraw_event),
                                cursor,
                                &mut window.renderer,
                                &mut clipboard,
                                &mut messages,
                            );

                            enforce_message_batch(&mut messages);
                            if message_count == messages.len()
                                && !state.has_layout_changed()
                            {
                                break state;
                            }

                            if redraw_count >= 2 {
                                log::warn!(
                                    "More than 3 consecutive RedrawRequested events \
                                    produced layout invalidation"
                                );

                                break state;
                            }

                            redraw_count += 1;

                            if !messages.is_empty() {
                                let caches: FxHashMap<_, _> =
                                    ManuallyDrop::into_inner(user_interfaces)
                                        .into_iter()
                                        .map(|(id, interface)| (id, interface.into_cache()))
                                        .collect();

                                let (actions, _, terminal_changed, _) =
                                    update(&mut program, &mut runtime, &mut messages);
                                if terminal_changed {
                                    window_manager.mark_terminal_change();
                                }

                                user_interfaces =
                                    ManuallyDrop::new(build_user_interfaces(
                                        &program,
                                        &mut window_manager,
                                        caches,
                                    ));

                                for action in actions {
                                    // Defer all window actions to avoid compositor
                                    // race conditions while redrawing
                                    if let Action::Window(_) = action {
                                        proxy.send_action(action);
                                        continue;
                                    }

                                    run_action(
                                        action,
                                        &program,
                                        &mut runtime,
                                        &mut compositor,
                                        &mut events,
                                        &mut messages,
                                        &mut clipboard,
                                        &mut control_sender,
                                        &mut user_interfaces,
                                        &mut window_manager,
                                        &mut ui_caches,
                                        &mut is_window_opening,
                                        &mut system_theme,
                                    );
                                }

                                for (window_id, window) in
                                    window_manager.iter_mut()
                                {
                                    // We are already redrawing this window
                                    if window_id == id {
                                        continue;
                                    }

                                    window.raw.request_redraw();
                                }

                                let Some(next_compositor) = compositor.as_mut()
                                else {
                                    continue 'next_event;
                                };

                                current_compositor = next_compositor;
                                window = window_manager.get_mut(id).unwrap();

                                // Window scale factor changed during a redraw request
                                if logical_size != window.state.logical_size() {
                                    logical_size = window.state.logical_size();

                                    log::debug!(
                                        "Window scale factor changed during a redraw request"
                                    );

                                    let ui = user_interfaces
                                        .remove(&id)
                                        .expect("Remove user interface");

                                    let layout_span = debug::layout(id);
                                    let _ = user_interfaces.insert(
                                        id,
                                        ui.relayout(logical_size, &mut window.renderer),
                                    );
                                    layout_span.finish();
                                }

                                interface =
                                    user_interfaces.get_mut(&id).unwrap();
                            }
                        };
                        interact_span.finish();

                        let draw_started = Instant::now();
                        if let Some(output) = window.terminal_output.as_mut() {
                            if output.wait_for_terminal_order(draw_started) {
                                continue;
                            }
                            output.begin_draw(draw_started);
                        }
                        let draw_span = debug::draw(id);
                        presentation_observer::begin_draw(id);
                        redraw_control::trace_stage(id, "draw");
                        interface.draw(
                            &mut window.renderer,
                            window.state.theme(),
                            &renderer::Style {
                                text_color: window.state.text_color(),
                            },
                            cursor,
                        );
                        draw_span.finish();

                        if let user_interface::State::Updated {
                            redraw_request,
                            input_method,
                            mouse_interaction,
                            ..
                        } = state
                        {
                            window.request_redraw(redraw_request);
                            window.request_input_method(input_method);
                            window.update_mouse(mouse_interaction);
                        }

                        runtime.broadcast(subscription::Event::Interaction {
                            window: id,
                            event: redraw_event,
                            status: core::event::Status::Ignored,
                            keyboard: None,
                        });

                        window.draw_preedit();

                        let present_span = debug::present(id);
                        let feedback = presentation_observer::prepare(id).or_else(|| {
                            window.raw.native_frame_feedback_requested().then(presentation_observer::next_serial).flatten()
                        });
                        let began = std::cell::Cell::new(false);
                        let mut present = || {
                            current_compositor.present(
                                &mut window.renderer,
                                window.surface.as_mut().expect("Configured surface"),
                                window.state.viewport(),
                                window.state.background_color(),
                                || {
                                    if let Some(serial) = feedback {
                                        began.set(window.raw.begin_native_frame_feedback(
                                            serial,
                                            physical_size.width,
                                            physical_size.height,
                                        ));
                                    }
                                    window.raw.pre_present_notify();
                                },
                            )
                        };
                        #[cfg(target_os = "linux")]
                        let (result, published) = if feedback.is_some() {
                            if window.raw.native_frame_feedback_is_surface_bound() {
                                wgpu_hal::vulkan::publication::observe_submission(present)
                            } else { wgpu_hal::vulkan::publication::observe(present) }
                        } else { (present(), false) };
                        #[cfg(not(target_os = "linux"))]
                        let (result, published) = (present(), false);
                        if let Some(serial) = feedback {
                            let known = result.is_ok() && began.get() && published;
                            window.raw.finish_native_frame_feedback(serial, known);
                            if !known { presentation_observer::cancel(id, serial); }
                        }
                        if result.is_ok() {
                            redraw_control::trace_stage(id, "submitted");
                            window.output_monitor.presented(
                                draw_started,
                                Instant::now(),
                                &mut window.terminal_output,
                            );
                        }
                        let mut rebuild_graphics = false;
                        match result {
                            Ok(()) => {
                                present_span.finish();
                                window.surface_recovery.recovered();
                            }
                            Err(error) => match error {
                                compositor::SurfaceError::OutOfMemory => {
                                    // This is an unrecoverable error.
                                    panic!("{error:?}");
                                }
                                compositor::SurfaceError::Outdated
                                | compositor::SurfaceError::Lost => {
                                    present_span.finish();

                                    // Reconfigure surface and try redrawing
                                    let physical_size =
                                        window.state.physical_size();

                                    if error == compositor::SurfaceError::Lost {
                                        // Destroy the old swapchain before allocating its replacement.
                                        drop(window.surface.take());
                                        window.raw.invalidate_native_frame_feedback();
                                        window.replace_surface(
                                            current_compositor,
                                            physical_size.width,
                                            physical_size.height,
                                        );
                                    } else {
                                        window.reconfigure_surface(
                                            current_compositor,
                                            physical_size.width,
                                            physical_size.height,
                                        );
                                    }

                                    let deadline = window.surface_recovery.failed(Instant::now());
                                    window.request_redraw(window::RedrawRequest::At(deadline));
                                }
                                _ => {
                                    present_span.finish();

                                    log::warn!(
                                        "Error {error:?} when \
                                        presenting surface."
                                    );

                                    // WGPU also reports a lost device as Other. Reusing
                                    // that device forever leaves the window showing the
                                    // lock screen's stale backing pixels after suspend.
                                    rebuild_graphics = error == compositor::SurfaceError::Other;
                                    let deadline = window.surface_recovery.failed(Instant::now());
                                    window.request_redraw(window::RedrawRequest::At(deadline));
                                }
                            },
                        }
                        if rebuild_graphics {
                            let raw = window.raw.clone();
                            let (sender, receiver) = oneshot::channel();
                            let display = display_handle.clone();
                            let shell = Shell::new(proxy.clone());
                            let wake_proxy = proxy.clone();
                            let previous = current_compositor.information();
                            let create = async move {
                                let result = compositor_for_window::<<P::Renderer as compositor::Default>::Compositor>(
                                    graphics_settings, display, raw, shell, Some(previous),
                                ).await;
                                let _ = sender.send(result);
                                let (sender, _receiver) = oneshot::channel();
                                wake_proxy.send_action(Action::Window(
                                    runtime::window::Action::GetLatest(sender),
                                ));
                            };
                            #[cfg(not(target_arch = "wasm32"))]
                            runtime.block_on(create);
                            #[cfg(target_arch = "wasm32")]
                            wasm_bindgen_futures::spawn_local(create);

                            match receiver.await.expect("Recreate compositor") {
                                Ok(mut replacement) => {
                                    // Keep native windows, UI state, application state and
                                    // PTYs. Every GPU resource must belong to the new device.
                                    for (_, window) in window_manager.iter_mut() {
                                        drop(window.surface.take());
                                        window.raw.invalidate_native_frame_feedback();
                                    }
                                    for (_, window) in window_manager.iter_mut() {
                                        let size = window.state.physical_size();
                                        window.renderer = replacement.create_renderer();
                                        window.replace_surface(
                                            &mut replacement, size.width, size.height,
                                        );
                                        window.surface_version = window.state.surface_version();
                                        window.raw.request_redraw();
                                    }
                                    compositor = Some(replacement);
                                    let caches = ManuallyDrop::into_inner(user_interfaces)
                                        .into_iter().map(|(id, ui)| (id, ui.into_cache())).collect();
                                    user_interfaces = ManuallyDrop::new(build_user_interfaces(
                                        &program, &mut window_manager, caches,
                                    ));
                                    log::info!("Graphics device and window surfaces recovered");
                                }
                                Err(error) => {
                                    // Retain the old state and retry on the paced deadline;
                                    // a temporarily unavailable GPU must not kill the shell.
                                    log::warn!("Could not recreate graphics compositor: {error}");
                                }
                            }
                        }
                    }
                    event::Event::WindowEvent {
                        event: window_event,
                        window_id,
                    } => {
                        if !is_daemon
                            && matches!(
                                window_event,
                                winit::event::WindowEvent::Destroyed
                            )
                            && !is_window_opening
                            && window_manager.is_empty()
                        {
                            control_sender
                                .start_send(Control::Exit)
                                .expect("Send control action");

                            continue;
                        }

                        let Some((id, window)) =
                            window_manager.get_mut_alias(window_id)
                        else {
                            continue;
                        };

                        if let winit::event::WindowEvent::NativeFramePresented { serial } = window_event {
                            presentation_observer::presented(id, serial);
                            continue;
                        }

                        window.output_monitor.window_event(&window_event);

                        // Observe native identity before conversion discards
                        // synthetic focus snapshots. Only real key presses
                        // may be consumed; releases and focus always continue.
                        if native_events::observe(id, &window_event) {
                            continue;
                        }

                        match window_event {
                            winit::event::WindowEvent::Resized(_)
                            | winit::event::WindowEvent::Focused(true)
                            | winit::event::WindowEvent::Occluded(false) => {
                                window.raw.request_redraw();
                            }
                            winit::event::WindowEvent::ThemeChanged(theme) => {
                                let mode = conversion::theme_mode(theme);

                                if mode != system_theme {
                                    system_theme = mode;

                                    runtime
                                        .broadcast(subscription::Event::SystemThemeChanged(mode));
                                }
                            }
                            _ => {}
                        }

                        if matches!(
                            window_event,
                            winit::event::WindowEvent::CloseRequested
                        ) && window.exit_on_close_request
                        {
                            restore_deferred_interfaces(
                                &program,
                                &mut window_manager,
                                &mut user_interfaces,
                                &mut deferred_interfaces,
                            );
                            run_action(
                                Action::Window(runtime::window::Action::Close(id)),
                                &program,
                                &mut runtime,
                                &mut compositor,
                                &mut events,
                                &mut messages,
                                &mut clipboard,
                                &mut control_sender,
                                &mut user_interfaces,
                                &mut window_manager,
                                &mut ui_caches,
                                &mut is_window_opening,
                                &mut system_theme,
                            );
                        } else {
                            window.state.update(&program, &window.raw, &window_event);

                            let keyboard = window.state.keyboard_metadata(&window_event);
                            if let Some(event) = conversion::window_event(
                                window_event,
                                window.state.scale_factor(),
                                window.state.modifiers(),
                            ) {
                                let pointer = pointer_batch::needs_position(&event)
                                    .then(|| window.state.cursor());
                                if matches!(event, core::Event::Mouse(core::mouse::Event::ButtonReleased(core::mouse::Button::Left))) {
                                    redraw_control::trace_stage(id, "release");
                                }
                                events.push((id, event, keyboard, pointer));
                            }
                        }
                    }
                    event::Event::AboutToWait => {
                        for (_, window) in window_manager.iter_mut() {
                            if window.refresh_output_monitor() {
                                window.raw.request_redraw();
                            }
                        }
                        force_refresh |= proxy.take_layout_request();
                        let fault_needs_refresh = subscription::Event::input_overloaded() && !fault_displayed;
                        if events.is_empty()
                            && messages.is_empty()
                            && window_manager.is_idle()
                            && !fault_needs_refresh
                            && !force_refresh
                        {
                            native_leases.clear();
                            proxy_leases.clear();
                            if wake_ack_pending {
                                for (_, window) in window_manager.iter_mut() { window.raw.request_redraw(); }
                                proxy.acknowledge_wake();
                                wake_ack_pending = false;
                            }
                            continue;
                        }

                        let native_events_pending = !events.is_empty();
                        if native_events_pending {
                            restore_deferred_interfaces(
                                &program,
                                &mut window_manager,
                                &mut user_interfaces,
                                &mut deferred_interfaces,
                            );
                        }
                        let mut uis_stale = force_refresh || fault_needs_refresh;
                        fault_displayed |= fault_needs_refresh;
                        force_refresh = false;

                        for (id, window) in window_manager.iter_mut() {
                            let interact_span = debug::interact(id);
                            let mut window_events = vec![];
                            // Keep native metadata aligned through widget dispatch.
                            // Ordinary key batches stay inline.
                            let mut key_snapshots =
                                smallvec::SmallVec::<[(usize, crate::futures::event::KeyboardMetadata); 8]>::new();

                            let mut pointer_batches = pointer_batch::Batches::default();
                            let mut remaining = Vec::new();
                            for (window_id, event, keyboard, pointer) in events.drain(..) {
                                if window_id == id {
                                    if matches!(event, core::Event::Mouse(core::mouse::Event::ButtonReleased(core::mouse::Button::Left))) {
                                        redraw_control::trace_stage(id, "dispatch");
                                    }
                                    if let Some(snapshot) = keyboard {
                                        key_snapshots.push((window_events.len(), snapshot));
                                    }
                                    window_events.push(event);
                                    if let Some(cursor) = pointer {
                                        pointer_batches.record(window_events.len(), cursor);
                                    }
                                } else {
                                    remaining.push((window_id, event, keyboard, pointer));
                                }
                            }
                            events = remaining;

                            if window_events.is_empty()
                                && (messages.is_empty() || deferred_interfaces.is_some())
                            {
                                continue;
                            }

                            let (ui_state, statuses) = user_interfaces
                                .get_mut(&id)
                                .map(|ui| pointer_batches.dispatch(
                                    &window_events,
                                    window.state.cursor(),
                                    |batch, cursor| {
                                        let result = ui.update(
                                            batch,
                                            cursor,
                                            &mut window.renderer,
                                            &mut clipboard,
                                            &mut messages,
                                        );
                                        enforce_message_batch(&mut messages);
                                        result
                                    },
                                ))
                                .expect("Get user interface");

                            #[cfg(feature = "unconditional-rendering")]
                            window.request_redraw(window::RedrawRequest::NextFrame);

                            match ui_state {
                                user_interface::State::Updated {
                                    redraw_request: _redraw_request,
                                    mouse_interaction,
                                    ..
                                } => {
                                    window.update_mouse(mouse_interaction);

                                    #[cfg(not(
                                        feature = "unconditional-rendering"
                                    ))]
                                    window.request_redraw(_redraw_request);
                                }
                                user_interface::State::Outdated => {
                                    uis_stale = true;
                                }
                            }

                            let mut key_snapshots = key_snapshots.into_iter().peekable();
                            for (index, (event, status)) in window_events
                                .into_iter()
                                .zip(statuses)
                                .enumerate()
                            {
                                let keyboard = key_snapshots
                                    .next_if(|(event_index, _)| *event_index == index)
                                    .map(|(_, snapshot)| snapshot);
                                runtime.broadcast(subscription::Event::Interaction {
                                    window: id,
                                    event,
                                    status,
                                    keyboard,
                                });
                            }

                            interact_span.finish();
                        }

                        for (id, event, keyboard, _) in events.drain(..) {
                            runtime.broadcast(subscription::Event::Interaction {
                                window: id,
                                event,
                                status: core::event::Status::Ignored,
                                keyboard,
                            });
                        }

                        if !messages.is_empty() || uis_stale {
                            let previous_interfaces = ManuallyDrop::into_inner(user_interfaces);
                            let cached_interfaces: FxHashMap<_, _> =
                                deferred_interfaces.take().unwrap_or_else(|| {
                                    previous_interfaces
                                        .into_iter()
                                        .map(|(id, ui)| (id, ui.into_cache()))
                                        .collect()
                                });

                            let (actions, update_redraw, terminal_changed, share_layout) =
                                update(&mut program, &mut runtime, &mut messages);
                            if terminal_changed {
                                window_manager.mark_terminal_change();
                            }
                            let immediate_redraw = uis_stale
                                || native_events_pending
                                || !actions.is_empty()
                                || update_redraw == redraw_control::Intent::Immediate;

                            let mut redraw_deferred = false;
                            if !immediate_redraw && update_redraw == redraw_control::Intent::TerminalOutput {
                                redraw_deferred = !wake_ack_pending && !window_manager.is_empty();
                                let now = Instant::now();
                                for (_, window) in window_manager.iter_mut() {
                                    if window.terminal_output.as_mut().is_none_or(|output| output.request(now)) {
                                        window.raw.request_redraw();
                                        redraw_deferred = false;
                                    }
                                }
                            } else if !immediate_redraw && update_redraw == redraw_control::Intent::EchoOnly {
                                let now = Instant::now();
                                for (_, window) in window_manager.iter_mut() {
                                    if let Some(output) = window.terminal_output.as_mut() {
                                        output.prioritize_echo(now);
                                    }
                                }
                            } else if !immediate_redraw
                                && matches!(update_redraw, redraw_control::Intent::AwaitEcho | redraw_control::Intent::EchoRelease)
                            {
                                let can_hold = !wake_ack_pending && window_manager.iter_mut().take(2).count() == 1;
                                let now = Instant::now();
                                for (_, window) in window_manager.iter_mut() {
                                    let deferred = can_hold && window.terminal_output.as_mut().is_some_and(|output| {
                                        if update_redraw == redraw_control::Intent::AwaitEcho {
                                            output.wait_for_echo(now);
                                            true
                                        } else {
                                            output.waiting_for_echo()
                                        }
                                    });
                                    if deferred {
                                        redraw_deferred = true;
                                    } else {
                                        window.raw.request_redraw();
                                    }
                                }
                            }

                            // Keep the original redraw request. An eligible
                            // alternate-screen batch can reuse its widget cache
                            // until the next draw, native event or widget action.
                            if share_layout && !redraw_deferred && !immediate_redraw
                                && !wake_ack_pending && cached_interfaces.len() == 1
                            {
                                let mut windows = window_manager.iter_mut();
                                if let Some((id, window)) = windows.next()
                                    && windows.next().is_none()
                                    && cached_interfaces.contains_key(&id)
                                    && window.surface.is_some()
                                    && window.surface_version == window.state.surface_version()
                                {
                                    let size = window.state.physical_size();
                                    if size.width > 0 && size.height > 0 {
                                        window.state.synchronize(&program, id, &window.raw);
                                        redraw_deferred = true;
                                    }
                                }
                            }

                            if redraw_deferred {
                                deferred_interfaces = Some(cached_interfaces);
                                user_interfaces = ManuallyDrop::new(FxHashMap::default());
                            } else {
                                user_interfaces = ManuallyDrop::new(build_user_interfaces(
                                    &program,
                                    &mut window_manager,
                                    cached_interfaces,
                                ));
                            }

                            for action in actions {
                                run_action(
                                    action,
                                    &program,
                                    &mut runtime,
                                    &mut compositor,
                                    &mut events,
                                    &mut messages,
                                    &mut clipboard,
                                    &mut control_sender,
                                    &mut user_interfaces,
                                    &mut window_manager,
                                    &mut ui_caches,
                                    &mut is_window_opening,
                                    &mut system_theme,
                                );
                            }

                            if immediate_redraw {
                                for (_, window) in window_manager.iter_mut() {
                                    window.raw.request_redraw();
                                }
                            }
                        }

                        if wake_ack_pending {
                            for (_, window) in window_manager.iter_mut() { window.raw.request_redraw(); }
                            proxy.acknowledge_wake();
                            wake_ack_pending = false;
                        }
                        // Actions can derive new messages/events for the next batch.
                        // Conservatively retain all origin credits until they drain.
                        if events.is_empty() && messages.is_empty() {
                            native_leases.clear();
                            proxy_leases.clear();
                        }
                        if let Some(redraw_at) = window_manager.redraw_at() {
                            let _ = control_sender
                                .start_send(Control::ChangeFlow(ControlFlow::WaitUntil(redraw_at)));
                        } else {
                            let _ =
                                control_sender.start_send(Control::ChangeFlow(ControlFlow::Wait));
                        }
                    }
                    _ => {}
                }
            }
            Event::Exit => break,
        }
    }

    let _ = ManuallyDrop::into_inner(user_interfaces);
}

fn restore_deferred_interfaces<'a, P, C>(
    program: &'a program::Instance<P>,
    window_manager: &mut WindowManager<P, C>,
    interfaces: &mut FxHashMap<window::Id, UserInterface<'a, P::Message, P::Theme, P::Renderer>>,
    deferred_interfaces: &mut Option<FxHashMap<window::Id, user_interface::Cache>>,
) where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    if let Some(caches) = deferred_interfaces.take() {
        *interfaces = build_user_interfaces(program, window_manager, caches);
    }
}

/// Builds a window's [`UserInterface`] for the [`Program`].
fn build_user_interface<'a, P: Program>(
    program: &'a program::Instance<P>,
    cache: user_interface::Cache,
    renderer: &mut P::Renderer,
    size: Size,
    id: window::Id,
) -> UserInterface<'a, P::Message, P::Theme, P::Renderer>
where
    P::Theme: theme::Base,
{
    let view_span = debug::view(id);
    let view = program.view(id);
    view_span.finish();

    let layout_span = debug::layout(id);
    let user_interface = UserInterface::build(view, size, cache, renderer);
    layout_span.finish();

    user_interface
}

// UI callbacks use Vec by contract. This limits retention after each callback,
// not arbitrary allocations performed inside trusted application/widget code.
fn enforce_message_batch<T>(messages: &mut Vec<T>) {
    if messages.len() > 4096 {
        subscription::Event::report_input_overload();
        messages.truncate(4096);
        messages.shrink_to(4096);
    }
}

fn update<P: Program, E: Executor>(
    program: &mut program::Instance<P>,
    runtime: &mut Runtime<E, Proxy<P::Message>, Action<P::Message>>,
    messages: &mut Vec<P::Message>,
) -> (Vec<Action<P::Message>>, redraw_control::Intent, bool, bool)
where
    P::Theme: theme::Base,
{
    use futures::futures;

    let mut actions = Vec::new();
    let mut redraw = redraw_control::Intent::Unchanged;
    let mut terminal_changed = false;
    let mut share_layout = !messages.is_empty();

    'messages: for message in messages.drain(..) {
        let (task, requests_redraw, changed, share) =
            redraw_control::measure_layout(|| runtime.enter(|| program.update(message)));
        // One primary-screen or unrelated message vetoes the whole batch.
        share_layout &= share;
        redraw = redraw.max(requests_redraw);
        terminal_changed |= changed;

        if let Some(mut stream) = runtime::task::into_stream(task) {
            let waker = futures::task::noop_waker_ref();
            let mut context = futures::task::Context::from_waker(waker);

            // Run immediately available actions synchronously (e.g. widget operations)
            loop {
                match runtime.enter(|| stream.poll_next_unpin(&mut context)) {
                    futures::task::Poll::Ready(Some(action)) => {
                        if let Err(action) = event_budget::admit_ready_action(&mut actions, action) {
                            // Reject the not-yet-applied batch explicitly rather
                            // than asynchronously reordering its tail after later
                            // input. The fault is permanent; nothing is replayed.
                            subscription::Event::report_input_overload();
                            drop(action);
                            actions.clear();
                            redraw = redraw_control::Intent::Immediate;
                            break 'messages;
                        }
                    }
                    futures::task::Poll::Ready(None) => {
                        break;
                    }
                    futures::task::Poll::Pending => {
                        runtime.run(stream);
                        break;
                    }
                }
            }
        }
    }

    let subscription = runtime.enter(|| program.subscription());
    let recipes = subscription::into_recipes(subscription.map(Action::Output));

    runtime.track(recipes);

    (actions, redraw, terminal_changed, share_layout)
}

fn run_action<'a, P, C>(
    action: Action<P::Message>,
    program: &'a program::Instance<P>,
    runtime: &mut Runtime<P::Executor, Proxy<P::Message>, Action<P::Message>>,
    compositor: &mut Option<C>,
    events: &mut Vec<QueuedEvent>,
    messages: &mut Vec<P::Message>,
    clipboard: &mut Clipboard,
    control_sender: &mut ControlSender,
    interfaces: &mut FxHashMap<window::Id, UserInterface<'a, P::Message, P::Theme, P::Renderer>>,
    window_manager: &mut WindowManager<P, C>,
    ui_caches: &mut FxHashMap<window::Id, user_interface::Cache>,
    is_window_opening: &mut bool,
    system_theme: &mut theme::Mode,
) where
    P: Program,
    C: Compositor<Renderer = P::Renderer> + 'static,
    P::Theme: theme::Base,
{
    use crate::runtime::clipboard;
    use crate::runtime::window;

    // Opaque host messages still reach its mandatory input-fault guard; ordinary
    // buffered runtime side effects must not run after an earlier action faults.
    if subscription::Event::input_overloaded()
        && !matches!(&action, Action::Output(_) | Action::Exit)
    {
        return;
    }
    match action {
        Action::Output(message) => {
            if messages.len() < 4096 {
                messages.push(message);
            } else {
                subscription::Event::report_input_overload();
            }
        }
        Action::Clipboard(action) => match action {
            clipboard::Action::Read { target, channel } => {
                clipboard.read_async(target, channel);
            }
            clipboard::Action::Write { target, contents } => {
                clipboard.write(target, contents);
            }
        },
        Action::Window(action) => match action {
            window::Action::Open(id, settings, channel) => {
                let monitor = window_manager.last_monitor();

                control_sender
                    .start_send(Control::CreateWindow {
                        id,
                        settings,
                        title: program.title(id),
                        scale_factor: program.scale_factor(id),
                        monitor,
                        on_open: channel,
                    })
                    .expect("Send control action");

                *is_window_opening = true;
            }
            window::Action::Close(id) => {
                let _ = ui_caches.remove(&id);
                let _ = interfaces.remove(&id);

                if let Some(window) = window_manager.remove(id) {
                    if clipboard.window_id() == Some(window.raw.id()) {
                        *clipboard = window_manager
                            .first()
                            .map(|window| window.raw.clone())
                            .map(Clipboard::connect)
                            .unwrap_or_else(Clipboard::unconnected);
                    }

                    events.push((id, core::Event::Window(core::window::Event::Closed), None, None));
                }

                if window_manager.is_empty() {
                    *compositor = None;
                }
            }
            window::Action::GetOldest(channel) => {
                let id =
                    window_manager.iter_mut().next().map(|(id, _window)| id);

                let _ = channel.send(id);
            }
            window::Action::GetLatest(channel) => {
                let id =
                    window_manager.iter_mut().last().map(|(id, _window)| id);

                let _ = channel.send(id);
            }
            window::Action::Drag(id) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = window.raw.drag_window();
                }
            }
            window::Action::DragResize(id, direction) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = window
                        .raw
                        .drag_resize_window(conversion::resize_direction(direction));
                }
            }
            window::Action::Resize(id, size) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = window.raw.request_inner_size(
                        winit::dpi::LogicalSize {
                            width: size.width,
                            height: size.height,
                        }
                        .to_physical::<f32>(f64::from(window.state.scale_factor())),
                    );
                }
            }
            window::Action::SetMinSize(id, size) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_min_inner_size(size.map(|size| {
                        winit::dpi::LogicalSize {
                            width: size.width,
                            height: size.height,
                        }
                        .to_physical::<f32>(f64::from(window.state.scale_factor()))
                    }));
                }
            }
            window::Action::SetMaxSize(id, size) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_max_inner_size(size.map(|size| {
                        winit::dpi::LogicalSize {
                            width: size.width,
                            height: size.height,
                        }
                        .to_physical::<f32>(f64::from(window.state.scale_factor()))
                    }));
                }
            }
            window::Action::SetResizeIncrements(id, increments) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_resize_increments(increments.map(|size| {
                        winit::dpi::LogicalSize {
                            width: size.width,
                            height: size.height,
                        }
                        .to_physical::<f32>(f64::from(window.state.scale_factor()))
                    }));
                }
            }
            window::Action::SetResizable(id, resizable) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_resizable(resizable);
                }
            }
            window::Action::GetSize(id, channel) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let size = window.logical_size();
                    let _ = channel.send(Size::new(size.width, size.height));
                }
            }
            window::Action::GetMaximized(id, channel) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = channel.send(window.raw.is_maximized());
                }
            }
            window::Action::Maximize(id, maximized) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_maximized(maximized);
                }
            }
            window::Action::GetMinimized(id, channel) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = channel.send(window.raw.is_minimized());
                }
            }
            window::Action::Minimize(id, minimized) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_minimized(minimized);
                }
            }
            window::Action::GetPosition(id, channel) => {
                if let Some(window) = window_manager.get(id) {
                    let position = window
                        .raw
                        .outer_position()
                        .map(|position| {
                            let position = position
                                .to_logical::<f32>(window.raw.scale_factor());

                            Point::new(position.x, position.y)
                        })
                        .ok();

                    let _ = channel.send(position);
                }
            }
            window::Action::GetScaleFactor(id, channel) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let scale_factor = window.raw.scale_factor();

                    let _ = channel.send(scale_factor as f32);
                }
            }
            window::Action::Move(id, position) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_outer_position(winit::dpi::LogicalPosition {
                        x: position.x,
                        y: position.y,
                    });
                }
            }
            window::Action::SetMode(id, mode) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_visible(conversion::visible(mode));
                    window
                        .raw
                        .set_fullscreen(conversion::fullscreen(window.raw.current_monitor(), mode));
                }
            }
            window::Action::SetIcon(id, icon) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_window_icon(conversion::icon(icon));
                }
            }
            window::Action::GetMode(id, channel) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let mode = if window.raw.is_visible().unwrap_or(true) {
                        conversion::mode(window.raw.fullscreen())
                    } else {
                        core::window::Mode::Hidden
                    };

                    let _ = channel.send(mode);
                }
            }
            window::Action::ToggleMaximize(id) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_maximized(!window.raw.is_maximized());
                }
            }
            window::Action::ToggleDecorations(id) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_decorations(!window.raw.is_decorated());
                }
            }
            window::Action::RequestUserAttention(id, attention_type) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window
                        .raw
                        .request_user_attention(attention_type.map(conversion::user_attention));
                }
            }
            window::Action::GainFocus(id) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.focus_window();
                }
            }
            window::Action::SetLevel(id, level) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window
                        .raw
                        .set_window_level(conversion::window_level(level));
                }
            }
            window::Action::ShowSystemMenu(id) => {
                if let Some(window) = window_manager.get_mut(id)
                    && let mouse::Cursor::Available(point) =
                        window.state.cursor()
                {
                    window.raw.show_window_menu(winit::dpi::LogicalPosition {
                        x: point.x,
                        y: point.y,
                    });
                }
            }
            window::Action::GetRawId(id, channel) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = channel.send(window.raw.id().into());
                }
            }
            window::Action::Run(id, f) => {
                if let Some(window) = window_manager.get_mut(id) {
                    f(window);
                }
            }
            window::Action::Screenshot(id, channel) => {
                if let Some(window) = window_manager.get_mut(id)
                    && let Some(compositor) = compositor
                {
                    let bytes = compositor.screenshot(
                        &mut window.renderer,
                        window.state.viewport(),
                        window.state.background_color(),
                    );

                    let _ = channel.send(core::window::Screenshot::new(
                        bytes,
                        window.state.physical_size(),
                        window.state.scale_factor(),
                    ));
                }
            }
            window::Action::EnableMousePassthrough(id) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = window.raw.set_cursor_hittest(false);
                }
            }
            window::Action::DisableMousePassthrough(id) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = window.raw.set_cursor_hittest(true);
                }
            }
            window::Action::GetMonitorSize(id, channel) => {
                if let Some(window) = window_manager.get(id) {
                    let size = window.raw.current_monitor().map(|monitor| {
                        let scale = window.state.scale_factor();
                        let size = monitor.size().to_logical(f64::from(scale));

                        Size::new(size.width, size.height)
                    });

                    let _ = channel.send(size);
                }
            }
            window::Action::SetAllowAutomaticTabbing(enabled) => {
                control_sender
                    .start_send(Control::SetAutomaticWindowTabbing(enabled))
                    .expect("Send control action");
            }
            window::Action::RedrawAll => {
                for (_id, window) in window_manager.iter_mut() {
                    window.raw.request_redraw();
                }
            }
            window::Action::RelayoutAll => {
                for (id, window) in window_manager.iter_mut() {
                    if let Some(ui) = interfaces.remove(&id) {
                        let _ = interfaces.insert(
                            id,
                            ui.relayout(window.state.logical_size(), &mut window.renderer),
                        );
                    }

                    window.raw.request_redraw();
                }
            }
        },
        Action::System(action) => match action {
            system::Action::GetInformation(_channel) => {
                #[cfg(feature = "sysinfo")]
                {
                    if let Some(compositor) = compositor {
                        let graphics_info = compositor.information();

                        let _ = std::thread::spawn(move || {
                            let information = system_information(graphics_info);

                            let _ = _channel.send(information);
                        });
                    }
                }
            }
            system::Action::GetTheme(channel) => {
                let _ = channel.send(*system_theme);
            }
            system::Action::NotifyTheme(mode) => {
                if mode != *system_theme {
                    *system_theme = mode;

                    runtime.broadcast(subscription::Event::SystemThemeChanged(mode));
                }

                let Some(theme) = conversion::window_theme(mode) else {
                    return;
                };

                for (_id, window) in window_manager.iter_mut() {
                    window.state.update(
                        program,
                        &window.raw,
                        &winit::event::WindowEvent::ThemeChanged(theme),
                    );
                }
            }
        },
        Action::Widget(operation) => {
            let mut current_operation = Some(operation);
            let mut chain_steps = 0;

            while let Some(mut operation) = current_operation.take() {
                for (id, ui) in interfaces.iter_mut() {
                    if let Some(window) = window_manager.get_mut(*id) {
                        ui.operate(&window.renderer, operation.as_mut());
                    }
                }

                match operation.finish() {
                    operation::Outcome::None => {}
                    operation::Outcome::Some(()) => {}
                    operation::Outcome::Chain(next) => {
                        chain_steps += 1;
                        if chain_steps >= 64 {
                            // A deferred chain could be overtaken by later
                            // actions. Reject explicitly instead of reordering.
                            subscription::Event::report_input_overload();
                            drop(next);
                            break;
                        }
                        current_operation = Some(next);
                    }
                }
            }
        }
        Action::Image(action) => match action {
            image::Action::Allocate(handle, sender) => {
                use core::Renderer as _;

                // TODO: Shared image cache in compositor
                if let Some((_id, window)) = window_manager.iter_mut().next() {
                    window.renderer.allocate_image(&handle, move |allocation| {
                        let _ = sender.send(allocation);
                    });
                }
            }
        },
        Action::LoadFont { bytes, channel } => {
            if let Some(compositor) = compositor {
                // TODO: Error handling (?)
                compositor.load_font(bytes.clone());

                let _ = channel.send(Ok(()));
            }
        }
        Action::Reload => {
            for (id, window) in window_manager.iter_mut() {
                let Some(ui) = interfaces.remove(&id) else {
                    continue;
                };

                let cache = ui.into_cache();
                let size = window.logical_size();

                let _ = interfaces.insert(
                    id,
                    build_user_interface(program, cache, &mut window.renderer, size, id),
                );

                window.raw.request_redraw();
            }
        }
        Action::Exit => {
            control_sender
                .start_send(Control::Exit)
                .expect("Send control action");
        }
    }
}

/// Build the user interface for every window.
pub fn build_user_interfaces<'a, P: Program, C>(
    program: &'a program::Instance<P>,
    window_manager: &mut WindowManager<P, C>,
    mut cached_user_interfaces: FxHashMap<window::Id, user_interface::Cache>,
) -> FxHashMap<window::Id, UserInterface<'a, P::Message, P::Theme, P::Renderer>>
where
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    for (id, window) in window_manager.iter_mut() {
        window.state.synchronize(program, id, &window.raw);
    }

    debug::theme_changed(|| {
        window_manager
            .first()
            .and_then(|window| theme::Base::palette(window.state.theme()))
    });

    cached_user_interfaces
        .drain()
        .filter_map(|(id, cache)| {
            let window = window_manager.get_mut(id)?;

            Some((
                id,
                build_user_interface(
                    program,
                    cache,
                    &mut window.renderer,
                    window.state.logical_size(),
                    id,
                ),
            ))
        })
        .collect()
}

/// Returns true if the provided event should cause a [`Program`] to
/// exit.
pub fn user_force_quit(
    event: &winit::event::WindowEvent,
    _modifiers: winit::keyboard::ModifiersState,
) -> bool {
    match event {
        #[cfg(target_os = "macos")]
        winit::event::WindowEvent::KeyboardInput {
            event:
                winit::event::KeyEvent {
                    logical_key: winit::keyboard::Key::Character(c),
                    state: winit::event::ElementState::Pressed,
                    ..
                },
            ..
        } if c == "q" && _modifiers.super_key() => true,
        _ => false,
    }
}

#[cfg(feature = "sysinfo")]
fn system_information(graphics: compositor::Information) -> system::Information {
    use sysinfo::{Process, System};

    let mut system = System::new_all();
    system.refresh_all();

    let cpu_brand = system
        .cpus()
        .first()
        .map(|cpu| cpu.brand().to_string())
        .unwrap_or_default();

    let memory_used = sysinfo::get_current_pid()
        .and_then(|pid| system.process(pid).ok_or("Process not found"))
        .map(Process::memory)
        .ok();

    system::Information {
        system_name: System::name(),
        system_kernel: System::kernel_version(),
        system_version: System::long_os_version(),
        system_short_version: System::os_version(),
        cpu_brand,
        cpu_cores: system.physical_core_count(),
        memory_total: system.total_memory(),
        memory_used,
        graphics_adapter: graphics.adapter,
        graphics_backend: graphics.backend,
    }
}

#[cfg(test)]
mod event_control_tests {
    use super::*;
    #[test]
    fn lifecycle_controls_coalesce_and_exit_has_reserved_priority() {
        let (mut sender, mut receiver) = control_channel();
        for i in 0..10_000 {
            sender.start_send(Control::SetAutomaticWindowTabbing(i % 2 == 0)).unwrap();
            sender.start_send(Control::ChangeFlow(winit::event_loop::ControlFlow::Wait)).unwrap();
        }
        sender.start_send(Control::Exit).unwrap();
        assert!(matches!(receiver.try_next(), Ok(Some(Control::Exit))));
        assert!(matches!(receiver.try_next(), Ok(Some(Control::SetAutomaticWindowTabbing(false)))));
        assert!(matches!(receiver.try_next(), Ok(Some(Control::ChangeFlow(_)))));
        assert!(receiver.try_next().is_err());
    }
    #[test]
    fn coalesced_deadline_retains_earliest_pending_wakeup() {
        use winit::event_loop::ControlFlow;
        let (mut sender, mut receiver) = control_channel();
        let now = Instant::now();
        let first = now + std::time::Duration::from_secs(1);
        sender.start_send(Control::ChangeFlow(ControlFlow::WaitUntil(first))).unwrap();
        sender.start_send(Control::ChangeFlow(ControlFlow::WaitUntil(first + std::time::Duration::from_secs(1)))).unwrap();
        sender.start_send(Control::ChangeFlow(ControlFlow::Wait)).unwrap();
        assert!(matches!(receiver.try_next(), Ok(Some(Control::ChangeFlow(ControlFlow::WaitUntil(at)))) if at == first));
    }
}
