//! Reset an explicitly scoped form or row's retained state at its identity boundary.
//! Remote editor, workflow forms and palette items use it; unrelated widgets stay intact.
//! Message tokens reject queued callbacks; this scope also retires pressed/input
//! state before a newly rendered callback can inherit it.
use crate::command_palette::viewport::Viewport;
use iced::advanced::widget::{operation, tree, Id, Operation, Tree};
use iced::advanced::{layout, mouse, overlay, renderer, Clipboard, Layout, Shell, Widget};
use iced::{keyboard, Element, Event, Length, Rectangle, Size, Vector};
use std::any::Any;
use std::cell::RefCell;
use std::sync::Arc;

/// Keep the content's parent stable while a transient overlay appears or expires.
/// Switching between a bare content widget and a Stack would discard the
/// content's retained focus, cursor and scroll state.
pub(crate) fn transient_overlay<'a, Message: 'a, Theme: 'a, Renderer: renderer::Renderer + 'a>(
    content: Element<'a, Message, Theme, Renderer>,
    overlay: Option<Element<'a, Message, Theme, Renderer>>,
) -> Element<'a, Message, Theme, Renderer> {
    iced::widget::Stack::with_children(std::iter::once(content).chain(overlay)).into()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QuickShortcut {
    Slot(usize),
    FileNames,
    Directories,
    Arguments,
}

impl QuickShortcut {
    fn resolve(
        value: &str,
        mods: keyboard::Modifiers,
        file_names: bool,
        directories: bool,
        arguments: bool,
    ) -> Option<Self> {
        if mods != keyboard::Modifiers::ALT {
            return None;
        }
        match value.as_bytes() {
            [digit @ b'1'..=b'9'] => Some(Self::Slot(usize::from(*digit - b'1'))),
            [b'n' | b'N'] if file_names => Some(Self::FileNames),
            [b'd' | b'D'] if directories => Some(Self::Directories),
            [b'a' | b'A'] if arguments => Some(Self::Arguments),
            _ => None,
        }
    }
}

struct QuickSelectInput<'a, Message> {
    file_names: bool,
    directories: bool,
    arguments: bool,
    on_press: Box<dyn Fn(QuickShortcut, keyboard::key::Physical) -> Option<Message> + 'a>,
}

struct Scope<'a, Message, Theme, Renderer, Key> {
    identity: Key,
    palette: Option<&'a RefCell<Viewport>>,
    close_trace: bool,
    quick_select: Option<QuickSelectInput<'a, Message>>,
    focus_pair: Option<FocusPair>,
    content: Element<'a, Message, Theme, Renderer>,
}

#[derive(Clone, Copy)]
struct FocusPair {
    first: &'static str,
    second: &'static str,
    scroll: &'static str,
}

#[derive(Default)]
struct FocusedField {
    id: Option<Id>,
    composing: bool,
}

impl Operation for FocusedField {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn focusable(
        &mut self,
        id: Option<&Id>,
        _bounds: Rectangle,
        state: &mut dyn operation::Focusable,
    ) {
        if state.is_focused() {
            self.id = id.cloned();
        }
    }

    fn custom(&mut self, _id: Option<&Id>, _bounds: Rectangle, state: &mut dyn Any) {
        self.composing |= crate::find_focus::composition_owns_focus_traversal(state);
    }
}

struct State<Key> {
    identity: Key,
}

#[derive(Clone)]
struct Epoch<T>(Arc<T>);

impl<T> PartialEq for Epoch<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

pub(crate) fn scope<'a, Message: 'a, Theme: 'a, Renderer: renderer::Renderer + 'a>(
    identity: Arc<impl Clone + 'static>,
    content: impl Into<Element<'a, Message, Theme, Renderer>>,
) -> Element<'a, Message, Theme, Renderer> {
    scope_key(Epoch(identity), content)
}

/// Reset retained input when a stable domain identity or action meaning changes.
/// Unlike a hash or a row position, the full key cannot alias another target.
pub(crate) fn scope_key<
    'a,
    Message: 'a,
    Theme: 'a,
    Renderer: renderer::Renderer + 'a,
    Key: Clone + PartialEq + 'static,
>(
    identity: Key,
    content: impl Into<Element<'a, Message, Theme, Renderer>>,
) -> Element<'a, Message, Theme, Renderer> {
    Element::new(Scope {
        palette: None,
        quick_select: None,
        identity,
        close_trace: false,
        focus_pair: None,
        content: content.into(),
    })
}

/// iced's TextInput would otherwise append the character before the application
/// can handle the shortcut. Keep this policy local to the requesting editor.
pub(crate) fn quick_select_input<'a, Message: 'a, Theme: 'a, Renderer: renderer::Renderer + 'a>(
    file_names: bool,
    directories: bool,
    arguments: bool,
    on_press: impl Fn(QuickShortcut, keyboard::key::Physical) -> Option<Message> + 'a,
    content: impl Into<Element<'a, Message, Theme, Renderer>>,
) -> Element<'a, Message, Theme, Renderer> {
    Element::new(Scope {
        palette: None,
        identity: (),
        close_trace: false,
        quick_select: Some(QuickSelectInput {
            file_names,
            directories,
            arguments,
            on_press: Box::new(on_press),
        }),
        focus_pair: None,
        content: content.into(),
    })
}

pub(crate) fn focus_pair<'a, Message: 'a, Theme: 'a, Renderer: renderer::Renderer + 'a>(
    first: &'static str,
    second: &'static str,
    scroll: &'static str,
    content: impl Into<Element<'a, Message, Theme, Renderer>>,
) -> Element<'a, Message, Theme, Renderer> {
    Element::new(Scope {
        palette: None,
        quick_select: None,
        identity: (),
        close_trace: false,
        focus_pair: Some(FocusPair {
            first,
            second,
            scroll,
        }),
        content: content.into(),
    })
}

/// Measure the scrollable after the header and its wrapped controls have
/// taken their space. The only child is the result column, one node per row.
pub(crate) fn palette_results<'a, Message: 'a, Theme: 'a, Renderer: renderer::Renderer + 'a>(
    viewport: &'a RefCell<Viewport>,
    content: impl Into<Element<'a, Message, Theme, Renderer>>,
) -> Element<'a, Message, Theme, Renderer> {
    Element::new(Scope {
        identity: (),
        close_trace: false,
        palette: Some(viewport),
        quick_select: None,
        focus_pair: None,
        content: content.into(),
    })
}

/// Observe the real close button without changing input ownership or callbacks.
pub(crate) fn close_button<'a, Message: 'a, Theme: 'a, Renderer: renderer::Renderer + 'a>(
    revision: u64,
    content: impl Into<Element<'a, Message, Theme, Renderer>>,
) -> Element<'a, Message, Theme, Renderer> {
    Element::new(Scope {
        palette: None,
        quick_select: None,
        identity: revision,
        close_trace: true,
        focus_pair: None,
        content: content.into(),
    })
}

impl<Message, Theme, Renderer: renderer::Renderer, Key: Clone + PartialEq + 'static>
    Widget<Message, Theme, Renderer> for Scope<'_, Message, Theme, Renderer, Key>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State<Key>>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State {
            identity: self.identity.clone(),
        })
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(self.content.as_widget())]
    }

    fn diff(&self, tree: &mut Tree) {
        let state = tree.state.downcast_mut::<State<Key>>();
        if state.identity == self.identity {
            tree.children[0].diff(self.content.as_widget());
        } else {
            state.identity = self.identity.clone();
            tree.children[0] = Tree::new(self.content.as_widget());
        }
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let node = self
            .content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits);
        if let Some(viewport) = self.palette {
            let mut page = viewport.borrow_mut();
            page.reset(node.size().height);
            if let Some(column) = node.children().first() {
                for row in column.children() {
                    let rect = row.bounds();
                    page.record(rect.y, rect.y + rect.height);
                }
            }
        }
        node
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if let (
            Some(shortcuts),
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Character(value),
                physical_key,
                modifiers,
                repeat,
                ..
            }),
        ) = (&self.quick_select, event)
        {
            if let Some(action) = QuickShortcut::resolve(
                value,
                *modifiers,
                shortcuts.file_names,
                shortcuts.directories,
                shortcuts.arguments,
            ) {
                if !repeat && !shell.is_event_captured() {
                    if let Some(message) = (shortcuts.on_press)(action, *physical_key) {
                        shell.publish(message);
                    }
                }
                shell.capture_event();
                return;
            }
        }
        let trace = self.close_trace
            && matches!(
                event,
                Event::Mouse(
                    mouse::Event::ButtonPressed(mouse::Button::Left)
                        | mouse::Event::ButtonReleased(mouse::Button::Left)
                )
            );
        if trace {
            crate::close_diagnostics::record(false, || {
                format!(
                "close_button_before event={event:?} cursor={:?} bounds={:?} over={} captured={} has_messages={}",
                cursor.position(), layout.bounds(), cursor.is_over(layout.bounds()),
                shell.is_event_captured(), !shell.is_empty()
            )
            });
        }
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if let (
            Some(pair),
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(keyboard::key::Named::Tab),
                modifiers,
                repeat,
                ..
            }),
        ) = (self.focus_pair, event)
        {
            if !shell.is_event_captured()
                && (modifiers.is_empty() || *modifiers == keyboard::Modifiers::SHIFT)
            {
                shell.capture_event();
                if *repeat {
                    return;
                }
                // Shift the retained field focus before the next event in
                // this input batch is delivered to the same widget tree.
                let content = self.content.as_widget_mut();
                let tree = &mut tree.children[0];
                let mut current = FocusedField::default();
                content.operate(tree, layout, renderer, &mut current);
                if current.composing {
                    return;
                }
                let next = match current.id {
                    Some(id) if id == Id::new(pair.first) => pair.second,
                    Some(_) => pair.first,
                    None if modifiers.shift() => pair.second,
                    None => pair.first,
                };
                let mut focus = operation::focusable::focus::<()>(Id::new(next));
                content.operate(tree, layout, renderer, &mut focus);
                let mut reveal =
                    crate::block_search_layout::reveal_operation::<()>(pair.scroll, next);
                content.operate(tree, layout, renderer, &mut reveal);
                if let operation::Outcome::Chain(mut scroll) = reveal.finish() {
                    content.operate(tree, layout, renderer, scroll.as_mut());
                }
                shell.request_redraw();
            }
        }
        if trace {
            crate::close_diagnostics::record(false, || {
                format!(
                    "close_button_after captured={} has_messages={}",
                    shell.is_event_captured(),
                    !shell.is_empty()
                )
            });
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn overlay<'a>(
        &'a mut self,
        tree: &'a mut Tree,
        layout: Layout<'a>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'a, Message, Theme, Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::widget::{button, Space};

    #[test]
    fn directory_shortcut_requires_an_unbound_exact_alt_chord() {
        use keyboard::Modifiers as M;
        for key in ["d", "D"] {
            assert_eq!(
                QuickShortcut::resolve(key, M::ALT, false, true, false),
                Some(QuickShortcut::Directories)
            );
            assert_eq!(
                QuickShortcut::resolve(key, M::ALT, true, false, false),
                None
            );
            for mods in [
                M::NONE,
                M::ALT | M::CTRL,
                M::ALT | M::SHIFT,
                M::ALT | M::LOGO,
            ] {
                assert_eq!(QuickShortcut::resolve(key, mods, true, true, false), None);
            }
        }
    }

    #[test]
    fn arguments_shortcut_requires_an_unbound_exact_alt_chord() {
        use keyboard::Modifiers as M;
        for key in ["a", "A"] {
            assert_eq!(
                QuickShortcut::resolve(key, M::ALT, false, false, true),
                Some(QuickShortcut::Arguments)
            );
            assert_eq!(QuickShortcut::resolve(key, M::ALT, true, true, false), None);
            for mods in [
                M::NONE,
                M::ALT | M::CTRL,
                M::ALT | M::SHIFT,
                M::ALT | M::LOGO,
            ] {
                assert_eq!(QuickShortcut::resolve(key, mods, true, true, true), None);
            }
        }
    }

    #[test]
    fn quick_select_names_and_slots_require_distinct_exact_alt_chords() {
        use keyboard::Modifiers as Mods;
        use QuickShortcut::{FileNames, Slot};
        let resolve = |key, mods, names| QuickShortcut::resolve(key, mods, names, false, false);

        assert_eq!(resolve("1", Mods::ALT, true), Some(Slot(0)));
        assert_eq!(resolve("9", Mods::ALT, false), Some(Slot(8)));
        for key in ["n", "N"] {
            assert_eq!(resolve(key, Mods::ALT, true), Some(FileNames));
            assert_eq!(resolve(key, Mods::ALT, false), None);
        }
        for key in ["0", "10", "m", "ñ"] {
            assert_eq!(resolve(key, Mods::ALT, true), None);
        }
        for mods in [
            Mods::NONE,
            Mods::ALT | Mods::CTRL,
            Mods::ALT | Mods::SHIFT,
            Mods::ALT | Mods::LOGO,
        ] {
            for key in ["1", "n"] {
                assert_eq!(resolve(key, mods, true), None);
            }
        }
    }

    #[test]
    fn toast_overlay_preserves_complete_query_and_replacement_input() {
        use crate::test_renderer::{software_renderer, HeadlessRenderer, InputState};
        use iced::keyboard::{self, key::Code, key::Physical, Key, Location, Modifiers};
        use iced::widget::{scrollable, text as label, text_input};

        fn input(tree: &mut Tree) -> &mut InputState {
            fn find(tree: &mut Tree) -> Option<&mut InputState> {
                if tree.tag == tree::Tag::of::<InputState>() {
                    Some(tree.state.downcast_mut::<InputState>())
                } else {
                    tree.children.iter_mut().find_map(find)
                }
            }
            find(tree).unwrap()
        }
        fn view(query: &str, toast: bool) -> Element<'_, String, iced::Theme, HeadlessRenderer> {
            let search = text_input("Search tasks", query).on_input(std::convert::identity);
            transient_overlay(
                scrollable(search).width(220).height(120).into(),
                toast.then(|| label("Task created").into()),
            )
        }
        fn press(
            tree: &mut Tree,
            query: &str,
            toast: bool,
            character: char,
            modifiers: Modifiers,
        ) -> Vec<String> {
            let renderer = software_renderer();
            let mut element = view(query, toast);
            tree.diff(element.as_widget());
            assert!(input(tree).is_focused());
            let viewport = Rectangle::with_size(Size::new(300.0, 160.0));
            let node = element.as_widget_mut().layout(
                tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, viewport.size()),
            );
            let key = Key::Character(character.to_string().into());
            let event = Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: Physical::Code(Code::KeyA),
                location: Location::Standard,
                modifiers,
                text: modifiers.is_empty().then(|| character.to_string().into()),
                repeat: false,
            });
            let mut modifier_messages = Vec::new();
            element.as_widget_mut().update(
                tree,
                &Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut modifier_messages),
                &viewport,
            );
            assert!(modifier_messages.is_empty());
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            element.as_widget_mut().update(
                tree,
                &event,
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &viewport,
            );
            assert!(
                shell.is_event_captured(),
                "query key must not reach the terminal"
            );
            messages
        }

        let mut query = String::new();
        let mut tree = Tree::new(view(&query, true).as_widget());
        input(&mut tree).focus();
        for (index, character) in "provider:missing".chars().enumerate() {
            query = press(
                &mut tree,
                &query,
                !(4..=9).contains(&index),
                character,
                Modifiers::empty(),
            )
            .pop()
            .unwrap();
        }
        assert_eq!(query, "provider:missing");
        assert!(press(&mut tree, &query, false, 'a', Modifiers::CTRL).is_empty());
        for (index, character) in "provider:codex status:created".chars().enumerate() {
            query = press(
                &mut tree,
                &query,
                (3..8).contains(&index),
                character,
                Modifiers::empty(),
            )
            .pop()
            .unwrap();
        }
        assert_eq!(query, "provider:codex status:created");
    }

    // Independent of iced_core's debug-only () renderer; never draws or loads assets.
    struct TestRenderer;

    impl renderer::Renderer for TestRenderer {
        fn start_layer(&mut self, _bounds: Rectangle) {}
        fn end_layer(&mut self) {}
        fn start_transformation(&mut self, _transformation: iced::Transformation) {}
        fn end_transformation(&mut self) {}
        fn fill_quad(&mut self, _quad: renderer::Quad, _background: impl Into<iced::Background>) {}
        fn reset(&mut self, _new_bounds: Rectangle) {}
        fn allocate_image(
            &mut self,
            _handle: &iced::advanced::image::Handle,
            callback: impl FnOnce(Result<iced::advanced::image::Allocation, iced::advanced::image::Error>)
                + Send
                + 'static,
        ) {
            callback(Err(iced::advanced::image::Error::Unsupported));
        }
    }

    // Exercise the real pinned Container draw boundary without fonts or a GPU.
    struct ViewportSpy<'a>(&'a std::cell::Cell<Option<Rectangle>>);

    impl<Message> Widget<Message, iced::Theme, TestRenderer> for ViewportSpy<'_> {
        fn size(&self) -> Size<Length> {
            Size::new(Length::Fill, Length::Fill)
        }

        fn layout(
            &mut self,
            _tree: &mut Tree,
            _renderer: &TestRenderer,
            limits: &layout::Limits,
        ) -> layout::Node {
            layout::Node::new(limits.max())
        }

        fn draw(
            &self,
            _tree: &Tree,
            _renderer: &mut TestRenderer,
            _theme: &iced::Theme,
            _style: &renderer::Style,
            _layout: Layout<'_>,
            _cursor: mouse::Cursor,
            viewport: &Rectangle,
        ) {
            self.0.set(Some(*viewport));
        }
    }

    fn container_viewport(
        clip: bool,
        available_height: f32,
        viewport: Rectangle,
    ) -> (Rectangle, Rectangle, Option<Rectangle>) {
        let received = std::cell::Cell::new(None);
        let child: Element<'_, (), iced::Theme, TestRenderer> =
            Element::new(ViewportSpy(&received));
        let mut container: Element<'_, (), iced::Theme, TestRenderer> =
            iced::widget::container(child)
                .width(200)
                .height(88)
                .padding(8)
                .clip(clip)
                .into();
        let mut tree = Tree::new(container.as_widget());
        let node = container
            .as_widget_mut()
            .layout(
                &mut tree,
                &TestRenderer,
                &layout::Limits::new(Size::ZERO, Size::new(220.0, available_height)),
            )
            .move_to(iced::Point::new(10.0, 20.0));
        container.as_widget().draw(
            &tree,
            &mut TestRenderer,
            &iced::Theme::Dark,
            &renderer::Style::default(),
            Layout::new(&node),
            mouse::Cursor::Unavailable,
            &viewport,
        );
        (node.bounds(), node.children()[0].bounds(), received.get())
    }

    #[test]
    fn clipped_container_bounds_infinite_tooltip_viewport_without_changing_layout() {
        let infinite = Rectangle::with_size(Size::INFINITE);
        for height in [1.0, 8.0, 88.0, 160.0] {
            let (bounds, child, clipped) = container_viewport(true, height, infinite);
            let (plain_bounds, plain_child, plain) = container_viewport(false, height, infinite);
            assert_eq!((bounds, child), (plain_bounds, plain_child));
            assert_eq!(bounds.height, height.min(88.0));
            assert_eq!(clipped, Some(bounds));
            assert_eq!(plain, Some(infinite));
        }
    }

    #[test]
    fn clipped_container_intersects_finite_parent_and_skips_outside_draw() {
        let viewport = Rectangle {
            x: 15.0,
            y: 22.0,
            width: 80.0,
            height: 3.0,
        };
        let (bounds, _, received) = container_viewport(true, 8.0, viewport);
        assert_eq!(received, bounds.intersection(&viewport));
        assert_eq!(received, Some(viewport));
        let outside = Rectangle {
            x: 500.0,
            y: 500.0,
            width: 10.0,
            height: 10.0,
        };
        assert_eq!(container_viewport(true, 88.0, outside).2, None);
    }

    fn preview_button(
        sequence: &crate::organism_preview::PreviewSequence,
        action: crate::organism_preview::PreviewAction,
        message: u8,
    ) -> Element<'static, u8, iced::Theme, TestRenderer> {
        scope(
            sequence.control_epoch(),
            scope(
                sequence.action_identity(action),
                button(Space::new().width(40).height(30)).on_press(message),
            ),
        )
    }

    #[test]
    fn preview_pause_and_hello_press_cannot_transfer_across_control_revisions() {
        use crate::organism_preview::{PreviewAction, PreviewSequence};
        use std::time::Duration;
        for old_action in [PreviewAction::Pause, PreviewAction::Hello] {
            let mut sequence = PreviewSequence::default();
            if old_action == PreviewAction::Pause {
                sequence.start(Duration::ZERO);
            }
            let mut old = preview_button(&sequence, old_action, 1);
            let mut tree = Tree::new(old.as_widget());
            assert!(send(
                &mut old,
                &mut tree,
                mouse::Event::ButtonPressed(mouse::Button::Left)
            )
            .is_empty());
            let next_action = if old_action == PreviewAction::Pause {
                sequence.pause(Duration::from_millis(500));
                PreviewAction::Resume
            } else {
                sequence.start(Duration::ZERO);
                sequence.stop();
                PreviewAction::Hello
            };
            let mut next = preview_button(&sequence, next_action, 2);
            tree.diff(next.as_widget());
            assert!(send(
                &mut next,
                &mut tree,
                mouse::Event::ButtonReleased(mouse::Button::Left)
            )
            .is_empty());
            assert!(send(
                &mut next,
                &mut tree,
                mouse::Event::ButtonPressed(mouse::Button::Left),
            )
            .is_empty());
            assert_eq!(
                send(
                    &mut next,
                    &mut tree,
                    mouse::Event::ButtonReleased(mouse::Button::Left)
                ),
                [2]
            );
        }
    }

    #[test]
    fn naturally_finished_demo_stop_press_cannot_become_play_without_epoch_mutation() {
        use crate::organism_preview::{PreviewAction, PreviewSequence};
        use std::time::Duration;
        let mut sequence = PreviewSequence::default();
        sequence.start(Duration::ZERO);
        let epoch = sequence.control_epoch();
        let mut old = preview_button(&sequence, PreviewAction::Stop, 1);
        let mut tree = Tree::new(old.as_widget());
        assert!(send(
            &mut old,
            &mut tree,
            mouse::Event::ButtonPressed(mouse::Button::Left),
        )
        .is_empty());
        assert_eq!(sequence.sample(Duration::from_secs(10)), None);
        assert!(Arc::ptr_eq(&epoch, &sequence.control_epoch()));
        let mut next = preview_button(&sequence, PreviewAction::Play, 2);
        tree.diff(next.as_widget());
        assert!(send(
            &mut next,
            &mut tree,
            mouse::Event::ButtonReleased(mouse::Button::Left)
        )
        .is_empty());
    }

    fn first_palette_button(
        palette: &crate::command_palette::PaletteState,
    ) -> Element<'static, u8, iced::Theme, TestRenderer> {
        let (index, _) = palette.filtered()[0];
        scope(
            palette.row_identity(index).unwrap(),
            button(Space::new().width(40).height(30)).on_press(index as u8),
        )
    }

    #[test]
    fn palette_filter_replacement_cannot_inherit_another_actions_pressed_button() {
        let mut palette = crate::command_palette::PaletteState::new();
        palette.open();
        let old_index = palette.filtered()[0].0;
        let mut old = first_palette_button(&palette);
        let mut tree = Tree::new(old.as_widget());
        assert!(send(
            &mut old,
            &mut tree,
            mouse::Event::ButtonPressed(mouse::Button::Left)
        )
        .is_empty());
        palette.set_query("hello");
        let new_index = palette.filtered()[0].0;
        assert_ne!(old_index, new_index);
        let mut replacement = first_palette_button(&palette);
        tree.diff(replacement.as_widget());
        assert!(send(
            &mut replacement,
            &mut tree,
            mouse::Event::ButtonReleased(mouse::Button::Left)
        )
        .is_empty());
        assert!(send(
            &mut replacement,
            &mut tree,
            mouse::Event::ButtonPressed(mouse::Button::Left)
        )
        .is_empty());
        assert_eq!(
            send(
                &mut replacement,
                &mut tree,
                mouse::Event::ButtonReleased(mouse::Button::Left)
            ),
            [new_index as u8]
        );
    }

    #[test]
    fn palette_same_item_retains_an_ordinary_press_across_query_redraw() {
        let mut palette = crate::command_palette::PaletteState::new();
        palette.open();
        palette.set_query("Greet companion");
        let index = palette.filtered()[0].0;
        let mut old = first_palette_button(&palette);
        let mut tree = Tree::new(old.as_widget());
        assert!(send(
            &mut old,
            &mut tree,
            mouse::Event::ButtonPressed(mouse::Button::Left)
        )
        .is_empty());
        palette.set_query("hello");
        assert_eq!(palette.filtered()[0].0, index);
        let mut redraw = first_palette_button(&palette);
        tree.diff(redraw.as_widget());
        assert_eq!(
            send(
                &mut redraw,
                &mut tree,
                mouse::Event::ButtonReleased(mouse::Button::Left)
            ),
            [index as u8]
        );
    }

    #[test]
    fn palette_query_preserves_outer_state_but_new_opening_resets_cached_subtree() {
        let mut palette = crate::command_palette::PaletteState::new();
        palette.open();
        let build = |palette: &crate::command_palette::PaletteState| -> Element<'static, u8, iced::Theme, TestRenderer> {
            scope(palette.epoch(), iced::widget::column![
                Space::new().width(20).height(20),
                first_palette_button(palette),
            ])
        };
        let old = build(&palette);
        let mut tree = Tree::new(old.as_widget());
        tree.children[0].children[0].state = tree::State::new(73_usize);
        palette.set_query("hello");
        let edited = build(&palette);
        tree.diff(edited.as_widget());
        assert_eq!(
            *tree.children[0].children[0].state.downcast_ref::<usize>(),
            73
        );
        palette.close();
        palette.open();
        let reopened = build(&palette);
        tree.diff(reopened.as_widget());
        assert!(matches!(
            tree.children[0].children[0].state,
            tree::State::None
        ));
    }

    #[test]
    fn picker_query_edits_retain_tree_but_same_shape_reopening_resets_it() {
        let mut picker = crate::workflow_picker::WorkflowPickerState::new(0, Vec::new());
        let content = || Space::new().width(20).height(20);
        let initial: Element<'_, (), iced::Theme, TestRenderer> =
            scope(picker.widget_identity(), content());
        let mut tree = Tree::new(initial.as_widget());
        tree.children[0].state = tree::State::new(41_usize);
        picker.set_query("query");
        let edited: Element<'_, (), iced::Theme, TestRenderer> =
            scope(picker.widget_identity(), content());
        tree.diff(edited.as_widget());
        assert_eq!(*tree.children[0].state.downcast_ref::<usize>(), 41);
        // The old tree is still cached when close/reopen occur in one app batch.
        let reopened = crate::workflow_picker::WorkflowPickerState::new(0, Vec::new());
        let replacement: Element<'_, (), iced::Theme, TestRenderer> =
            scope(reopened.widget_identity(), content());
        tree.diff(replacement.as_widget());
        assert!(matches!(tree.children[0].state, tree::State::None));
    }

    #[test]
    fn same_identity_preserves_sentinel_and_equal_length_new_identity_resets_it() {
        let identity = Arc::new(());
        let content = || Space::new().width(20).height(20);
        let initial: Element<'_, (), iced::Theme, TestRenderer> =
            scope(identity.clone(), content());
        let mut tree = Tree::new(initial.as_widget());
        tree.children[0].state = tree::State::new(41_usize);
        let same: Element<'_, (), iced::Theme, TestRenderer> = scope(identity.clone(), content());
        tree.diff(same.as_widget());
        assert_eq!(*tree.children[0].state.downcast_ref::<usize>(), 41);
        let changed: Element<'_, (), iced::Theme, TestRenderer> = scope(Arc::new(()), content());
        tree.diff(changed.as_widget());
        assert_eq!(tree.children.len(), 1);
        assert!(matches!(tree.children[0].state, tree::State::None));
    }

    #[test]
    fn epoch_reset_is_limited_to_the_remote_editor_subtree() {
        let identity = Arc::new(());
        let build = |identity| {
            iced::widget::column![
                Space::new().width(20).height(20),
                scope(identity, Space::new().width(20).height(20)),
            ]
        };
        let old: Element<'_, (), iced::Theme, TestRenderer> = build(identity).into();
        let mut tree = Tree::new(old.as_widget());
        tree.children[0].state = tree::State::new(73_usize);
        tree.children[1].children[0].state = tree::State::new(41_usize);
        let new: Element<'_, (), iced::Theme, TestRenderer> = build(Arc::new(())).into();
        tree.diff(new.as_widget());
        assert_eq!(*tree.children[0].state.downcast_ref::<usize>(), 73);
        assert!(matches!(
            tree.children[1].children[0].state,
            tree::State::None
        ));
    }

    fn send(
        element: &mut Element<'_, u8, iced::Theme, TestRenderer>,
        tree: &mut Tree,
        event: mouse::Event,
    ) -> Vec<u8> {
        let node = element.as_widget_mut().layout(
            tree,
            &TestRenderer,
            &layout::Limits::new(Size::ZERO, Size::new(100.0, 100.0)),
        );
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        element.as_widget_mut().update(
            tree,
            &Event::Mouse(event),
            Layout::new(&node),
            mouse::Cursor::Available(iced::Point::new(10.0, 10.0)),
            &TestRenderer,
            &mut iced::advanced::clipboard::Null,
            &mut shell,
            &Rectangle::with_size(Size::new(100.0, 100.0)),
        );
        messages
    }

    #[test]
    fn close_diagnostic_scope_preserves_click_and_revision_boundaries() {
        for changed in [false, true] {
            let view = |revision, message| {
                close_button(
                    revision,
                    button(Space::new().width(40).height(30)).on_press(message),
                )
            };
            let mut old: Element<'_, u8, iced::Theme, TestRenderer> = view(1, 1);
            let mut tree = Tree::new(old.as_widget());
            assert!(send(
                &mut old,
                &mut tree,
                mouse::Event::ButtonPressed(mouse::Button::Left)
            )
            .is_empty());
            let mut next = view(if changed { 2 } else { 1 }, 2);
            tree.diff(next.as_widget());
            let messages = send(
                &mut next,
                &mut tree,
                mouse::Event::ButtonReleased(mouse::Button::Left),
            );
            assert_eq!(messages, if changed { vec![] } else { vec![2] });
        }
    }

    #[test]
    fn pressed_button_cannot_publish_replacement_callback_after_epoch_change() {
        let identity = Arc::new(());
        let content = |message| button(Space::new().width(40).height(30)).on_press(message);
        let mut old: Element<'_, u8, iced::Theme, TestRenderer> =
            scope(identity.clone(), content(1));
        let mut tree = Tree::new(old.as_widget());
        assert!(send(
            &mut old,
            &mut tree,
            mouse::Event::ButtonPressed(mouse::Button::Left)
        )
        .is_empty());
        let mut replacement: Element<'_, u8, iced::Theme, TestRenderer> =
            scope(Arc::new(()), content(2));
        tree.diff(replacement.as_widget());
        assert!(send(
            &mut replacement,
            &mut tree,
            mouse::Event::ButtonReleased(mouse::Button::Left)
        )
        .is_empty());
        assert!(send(
            &mut replacement,
            &mut tree,
            mouse::Event::ButtonPressed(mouse::Button::Left)
        )
        .is_empty());
        assert_eq!(
            send(
                &mut replacement,
                &mut tree,
                mouse::Event::ButtonReleased(mouse::Button::Left)
            ),
            [2]
        );
    }

    #[test]
    fn pressed_history_row_cannot_follow_the_same_slot_to_the_next_page() {
        use crate::history_picker::{HistoryAction, HistoryPickerState, MAX_RESULTS};
        use jterm_core::command_history::CommandHistoryRecord;

        // Even equal commands can refer to distinct executions.
        let record = CommandHistoryRecord {
            command: "cargo test".into(),
            cwd: None,
            exit_code: 0,
            end_time_ms: None,
        };
        let mut state = HistoryPickerState::new(vec![record; MAX_RESULTS + 1]);
        let first_row =
            |state: &HistoryPickerState| -> Element<'static, u8, iced::Theme, TestRenderer> {
                scope(
                    state.page_records().next().unwrap().clone(),
                    button(Space::new().width(40).height(30)).on_press(1),
                )
            };
        let mut first = first_row(&state);
        let mut tree = Tree::new(first.as_widget());
        send(
            &mut first,
            &mut tree,
            mouse::Event::ButtonPressed(mouse::Button::Left),
        );
        state.apply_action(HistoryAction::NextPage);
        let mut next = first_row(&state);
        tree.diff(next.as_widget());
        assert!(send(
            &mut next,
            &mut tree,
            mouse::Event::ButtonReleased(mouse::Button::Left)
        )
        .is_empty());
    }

    #[test]
    fn same_epoch_preserves_an_ordinary_button_press_until_release() {
        let identity = Arc::new(());
        let content = || button(Space::new().width(40).height(30)).on_press(7);
        let mut old: Element<'_, u8, iced::Theme, TestRenderer> =
            scope(identity.clone(), content());
        let mut tree = Tree::new(old.as_widget());
        assert!(send(
            &mut old,
            &mut tree,
            mouse::Event::ButtonPressed(mouse::Button::Left)
        )
        .is_empty());
        let mut redraw: Element<'_, u8, iced::Theme, TestRenderer> = scope(identity, content());
        tree.diff(redraw.as_widget());
        assert_eq!(
            send(
                &mut redraw,
                &mut tree,
                mouse::Event::ButtonReleased(mouse::Button::Left)
            ),
            [7]
        );
    }

    #[test]
    fn session_action_press_cannot_transfer_to_replacement_or_changed_action() {
        let key = ("codex".to_owned(), "session-a".to_owned(), false, false);
        let content = |message| button(Space::new().width(40).height(30)).on_press(message);
        for replacement in [
            ("codex".to_owned(), "session-b".to_owned(), false, false),
            ("claude".to_owned(), "session-a".to_owned(), false, false),
            ("codex".to_owned(), "session-a".to_owned(), true, false),
            ("codex".to_owned(), "session-a".to_owned(), false, true),
        ] {
            let mut old: Element<'_, u8, iced::Theme, TestRenderer> =
                scope_key(key.clone(), content(1));
            let mut tree = Tree::new(old.as_widget());
            assert!(send(
                &mut old,
                &mut tree,
                mouse::Event::ButtonPressed(mouse::Button::Left)
            )
            .is_empty());
            let mut next = scope_key(replacement.clone(), content(2));
            tree.diff(next.as_widget());
            assert!(send(
                &mut next,
                &mut tree,
                mouse::Event::ButtonReleased(mouse::Button::Left)
            )
            .is_empty());
            assert!(send(
                &mut next,
                &mut tree,
                mouse::Event::ButtonPressed(mouse::Button::Left)
            )
            .is_empty());
            let mut redraw = scope_key(replacement, content(2));
            tree.diff(redraw.as_widget());
            assert_eq!(
                send(
                    &mut redraw,
                    &mut tree,
                    mouse::Event::ButtonReleased(mouse::Button::Left)
                ),
                [2]
            );
        }
    }
}
