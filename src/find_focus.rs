//! Restore Find keyboard focus without moving its caret or reversing selection.
use iced::advanced::text;
use iced::advanced::widget::{operation, Id, Operation};
use iced::advanced::widget::{tree, Tree};
use iced::advanced::{layout, mouse, overlay, renderer, Clipboard, Layout, Shell, Widget};
use iced::widget::text_input::{self, Value};
use iced::{keyboard, Element, Event, Length, Rectangle, Size, Vector};
use std::any::Any;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

type Shortcut<'a, Message> = Box<dyn Fn(&keyboard::Event) -> Option<Message> + 'a>;

struct Input<'a, Message, Theme, Renderer> {
    id: Id,
    value: Value,
    content: Element<'a, Message, Theme, Renderer>,
    shortcut: Option<Shortcut<'a, Message>>,
    interaction_enabled: bool,
    switcher: Option<SwitcherKeys>,
}

/// An Iced event batch reaches the current editor before any of its
/// uncaptured keys reach the subscription. After Return, keep subsequent
/// presses on that same ordered stream until the switcher handles Return.
/// Each opening owns its own flag, including across intervening redraws.
#[derive(Clone, Debug, Default)]
pub(crate) struct SwitcherKeys(Arc<AtomicBool>);

impl SwitcherKeys {
    pub(crate) fn handled(&self) {
        self.0.store(false, Ordering::Relaxed);
    }

    pub(crate) fn pending(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

enum Composition {
    Idle,
    Active,
    // Empty preedit can mean either candidate confirmation or cancellation
    // without a later Commit/Closed. Own at most one fresh candidate key.
    Empty,
}

impl Composition {
    fn cancel(&mut self) {
        if matches!(self, Self::Active) {
            *self = Self::Empty;
        }
    }

    fn owns_key(&mut self) -> bool {
        match self {
            Self::Idle => false,
            Self::Active => true,
            // Empty preedit may precede Commit or an unreported cancellation.
            // Own one fresh press, then let keyboard commands resume.
            Self::Empty => {
                *self = Self::Idle;
                true
            }
        }
    }
}

pub(crate) fn composition_owns_focus_traversal(state: &mut dyn Any) -> bool {
    state
        .downcast_mut::<Composition>()
        .is_some_and(Composition::owns_key)
}

/// Once a shortcut is accepted, its physical key can autorepeat as
/// plain text if the modifiers lift first. A fresh press always recovers
/// from a missed release, such as a focus transfer between widgets.
#[derive(Default)]
pub(crate) struct ShortcutHold(Option<keyboard::key::Physical>);

impl ShortcutHold {
    pub(crate) fn claim(&mut self, key: keyboard::key::Physical) {
        self.0 = Some(key);
    }

    pub(crate) fn release(&mut self, key: keyboard::key::Physical) {
        if self.0 == Some(key) {
            self.0 = None;
        }
    }

    pub(crate) fn consumes_repeat(&mut self, event: &keyboard::Event) -> bool {
        match event {
            keyboard::Event::KeyPressed {
                physical_key,
                repeat: true,
                ..
            } => {
                return self.0 == Some(*physical_key);
            }
            keyboard::Event::KeyReleased { physical_key, .. }
            | keyboard::Event::KeyPressed { physical_key, .. } => self.release(*physical_key),
            _ => {}
        }
        false
    }
}

struct InputState {
    shortcut_hold: ShortcutHold,
    composition: Composition,
    window_focused: bool,
}

fn sync_input_ownership<P: text::Paragraph + 'static>(
    tree: &mut Tree,
    interaction_enabled: bool,
) -> bool {
    let owns_input = interaction_enabled
        && tree.children[0]
            .state
            .downcast_ref::<text_input::State<P>>()
            .is_focused();
    if !owns_input {
        tree.state.downcast_mut::<InputState>().composition.cancel();
    }
    owns_input
}

pub(crate) fn reveal_chord(event: &keyboard::Event) -> bool {
    matches!(event, keyboard::Event::KeyPressed {
        key: keyboard::Key::Named(keyboard::key::Named::Enter),
        modifiers, ..
    } if modifiers.control() && !modifiers.shift() && !modifiers.alt() && !modifiers.logo())
}

/// Route app shortcuts from the focused Find input before ordinary editing.
pub(crate) fn input<
    'a,
    Message: Clone + 'a,
    Theme: text_input::Catalog + 'a,
    Renderer: text::Renderer + 'a,
>(
    id: Id,
    value: &str,
    content: text_input::TextInput<'a, Message, Theme, Renderer>,
    shortcut: Option<Shortcut<'a, Message>>,
    interaction_enabled: bool,
) -> Element<'a, Message, Theme, Renderer> {
    Element::new(Input {
        id: id.clone(),
        value: Value::new(value),
        content: content.id(id).into(),
        shortcut,
        interaction_enabled,
        switcher: None,
    })
}

pub(crate) fn switcher_input<
    'a,
    Message: Clone + 'a,
    Theme: text_input::Catalog + 'a,
    Renderer: text::Renderer + 'a,
>(
    id: Id,
    value: &str,
    content: text_input::TextInput<'a, Message, Theme, Renderer>,
    keys: SwitcherKeys,
) -> Element<'a, Message, Theme, Renderer> {
    Element::new(Input {
        id: id.clone(),
        value: Value::new(value),
        content: content.id(id).into(),
        shortcut: None,
        interaction_enabled: true,
        switcher: Some(keys),
    })
}

impl<Message, Theme, Renderer: text::Renderer> Widget<Message, Theme, Renderer>
    for Input<'_, Message, Theme, Renderer>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<InputState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(InputState {
            shortcut_hold: ShortcutHold::default(),
            composition: Composition::Idle,
            window_focused: true,
        })
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(self.content.as_widget())]
    }
    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
        sync_input_ownership::<Renderer::Paragraph>(tree, self.interaction_enabled);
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
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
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
        let owns_input =
            sync_input_ownership::<Renderer::Paragraph>(tree, self.interaction_enabled);
        let state = tree.state.downcast_mut::<InputState>();
        if !self.interaction_enabled || !state.window_focused {
            return;
        }
        if owns_input {
            operation.custom(Some(&self.id), layout.bounds(), &mut state.composition);
        }
        let mut request = RestoreFocus(false);
        operation.custom(Some(&self.id), layout.bounds(), &mut request);
        if request.0 {
            let state = tree.children[0]
                .state
                .downcast_mut::<text_input::State<Renderer::Paragraph>>();
            restore_focus(state, &self.value);
        }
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
        let owns_input =
            sync_input_ownership::<Renderer::Paragraph>(tree, self.interaction_enabled);
        let state = tree.state.downcast_mut::<InputState>();
        if matches!(
            event,
            Event::Keyboard(keyboard::Event::KeyPressed { .. }) | Event::InputMethod(_)
        ) {
            // Iced keeps the caret when a modal covers the field or the
            // window loses focus. The child editor can still replace the
            // selection on a queued key or IME commit in either state.
            if !self.interaction_enabled {
                return; // Leave the event to the covering surface.
            }
            if !state.window_focused {
                // Find leaves keys (including Ctrl+Enter) to WindowKey, which
                // owns the native key latch and rejects unfocused Find actions.
                // The switcher must still consume its queued Return. A late
                // IME commit should never fall through to the terminal.
                if self.switcher.is_some() || matches!(event, Event::InputMethod(_)) {
                    shell.capture_event();
                }
                return;
            }
        }
        if let Some(keys) = &self.switcher {
            use keyboard::{key::Named, Key, Modifiers};
            match event {
                Event::Keyboard(keyboard::Event::KeyPressed {
                    key,
                    modifiers,
                    repeat,
                    ..
                }) if owns_input => {
                    let enter = matches!(key, Key::Named(Named::Enter));
                    let edge = *modifiers == Modifiers::CTRL
                        && matches!(key, Key::Named(Named::Home | Named::End));
                    if keys.pending() {
                        // Do not carry a held filter key across the switch.
                        if *repeat && !enter {
                            shell.capture_event();
                        }
                        return;
                    }
                    if enter || edge {
                        if state.composition.owns_key() {
                            shell.capture_event();
                        } else if enter && !repeat {
                            keys.0.store(true, Ordering::Relaxed);
                        }
                        // Leave it Ignored so WindowKey owns the press,
                        // including the native Return latch and key metadata.
                        return;
                    }
                }
                Event::InputMethod(_) if keys.pending() => {
                    // A late candidate belongs to the outgoing editor. Never
                    // reinterpret it as terminal text or a new filter.
                    shell.capture_event();
                    return;
                }
                _ => {}
            }
        }
        match event {
            Event::InputMethod(iced::advanced::input_method::Event::Preedit(text, _))
                if owns_input && state.window_focused =>
            {
                // X11 can start composition with empty preedit as well.
                state.composition = if text.is_empty() {
                    Composition::Empty
                } else {
                    Composition::Active
                };
            }
            Event::InputMethod(
                iced::advanced::input_method::Event::Opened
                | iced::advanced::input_method::Event::Closed
                | iced::advanced::input_method::Event::Commit(_),
            ) => state.composition = Composition::Idle,
            Event::Window(iced::window::Event::Unfocused) => {
                state.window_focused = false;
                state.shortcut_hold = ShortcutHold::default();
                state.composition.cancel();
            }
            Event::Window(iced::window::Event::Focused) => state.window_focused = true,
            Event::Keyboard(event) if owns_input && state.window_focused => {
                if state.shortcut_hold.consumes_repeat(event) {
                    shell.capture_event();
                    return;
                }
                if let Some(message) = self.shortcut.as_ref().and_then(|shortcut| shortcut(event)) {
                    if let keyboard::Event::KeyPressed {
                        repeat: false,
                        physical_key,
                        ..
                    } = event
                    {
                        if !state.composition.owns_key() {
                            state.shortcut_hold.claim(*physical_key);
                            shell.publish(message);
                        }
                    }
                    // A captured shortcut must never also edit the query or
                    // reach the terminal input route.
                    shell.capture_event();
                    return;
                }
            }
            _ => {}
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
        sync_input_ownership::<Renderer::Paragraph>(tree, self.interaction_enabled);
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

struct RestoreFocus(bool);

pub(crate) fn refocus<T: Send + 'static>(id: Id) -> iced::Task<T> {
    iced::advanced::widget::operate(Refocus::new(id))
}

struct Refocus {
    target: Id,
    restored: bool,
}

impl Refocus {
    fn new(target: Id) -> Self {
        Self {
            target,
            restored: false,
        }
    }
}

impl<T> Operation<T> for Refocus {
    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation<T>)) {
        visit(self);
    }
    fn custom(&mut self, id: Option<&Id>, _: Rectangle, state: &mut dyn Any) {
        if id == Some(&self.target) {
            if let Some(request) = state.downcast_mut::<RestoreFocus>() {
                request.0 = true;
                self.restored = true;
            }
        }
    }
    fn finish(&self) -> operation::Outcome<T> {
        // A queued operation can outlive Find. Only release other editors
        // after a visible, enabled Find has actually accepted focus.
        if self.restored {
            operation::Outcome::Chain(Box::new(UnfocusOthers(self.target.clone())))
        } else {
            operation::Outcome::None
        }
    }
}

struct UnfocusOthers(Id);

impl<T> Operation<T> for UnfocusOthers {
    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation<T>)) {
        visit(self);
    }
    fn focusable(&mut self, id: Option<&Id>, _: Rectangle, state: &mut dyn operation::Focusable) {
        if id != Some(&self.0) {
            state.unfocus();
        }
    }
}

fn restore_focus<P: text::Paragraph>(state: &mut text_input::State<P>, value: &Value) {
    let cursor = state.cursor().state(value);
    state.focus();
    match cursor {
        text_input::cursor::State::Index(index) => state.move_cursor_to(index),
        text_input::cursor::State::Selection { start, end } => state.select_range(start, end),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_renderer::{software_renderer, HeadlessRenderer, InputState};
    use iced::widget::{button, row, text_input};

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Message {
        Input(String),
        Toggle,
    }

    fn state(tree: &mut Tree) -> &mut InputState {
        tree.children[0].children[0]
            .state
            .downcast_mut::<InputState>()
    }

    #[test]
    fn tab_switcher_editor_keeps_paste_and_ime_before_routing_return() {
        use iced::advanced::{clipboard, input_method::Event as Ime};
        use keyboard::{
            key::{Code, Named, Physical},
            Key, Location, Modifiers,
        };
        struct Clipboard;
        impl iced::advanced::Clipboard for Clipboard {
            fn read(&self, _: clipboard::Kind) -> Option<String> {
                Some("模拟".into())
            }
            fn write(&mut self, _: clipboard::Kind, _: String) {}
        }
        let keys = SwitcherKeys::default();
        let renderer = software_renderer();
        let mut element: Element<'_, Message, iced::Theme, HeadlessRenderer> = switcher_input(
            Id::new("switcher"),
            "",
            text_input("", "").on_input(Message::Input),
            keys.clone(),
        );
        let mut tree = Tree::new(element.as_widget());
        let viewport = Rectangle::with_size(Size::new(320.0, 48.0));
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, viewport.size()),
        );
        tree.children[0].state.downcast_mut::<InputState>().focus();
        let mut messages = Vec::new();
        let mut captured = |event| {
            let mut shell = Shell::new(&mut messages);
            element.as_widget_mut().update(
                &mut tree,
                &event,
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &renderer,
                &mut Clipboard,
                &mut shell,
                &viewport,
            );
            shell.is_event_captured()
        };
        let key = |key: Key, code, modifiers, repeat| {
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: Physical::Code(code),
                location: Location::Standard,
                modifiers,
                text: None,
                repeat,
            })
        };
        let enter = || {
            key(
                Key::Named(Named::Enter),
                Code::Enter,
                Modifiers::NONE,
                false,
            )
        };
        captured(Event::Window(iced::window::Event::Unfocused));
        assert!(captured(enter()));
        assert!(captured(Event::InputMethod(Ime::Commit("stale".into()))));
        assert!(!keys.pending());
        captured(Event::Window(iced::window::Event::Focused));
        for (named, code) in [(Named::Home, Code::Home), (Named::End, Code::End)] {
            assert!(captured(key(
                Key::Named(named),
                code,
                Modifiers::NONE,
                false
            )));
            assert!(!captured(key(
                Key::Named(named),
                code,
                Modifiers::CTRL,
                false
            )));
        }
        captured(Event::Keyboard(keyboard::Event::ModifiersChanged(
            Modifiers::CTRL,
        )));
        assert!(captured(key(
            Key::Character("v".into()),
            Code::KeyV,
            Modifiers::CTRL,
            false
        )));
        captured(Event::Keyboard(keyboard::Event::ModifiersChanged(
            Modifiers::NONE,
        )));
        captured(Event::InputMethod(Ime::Preedit("候".into(), None)));
        assert!(captured(enter()));
        assert!(!keys.pending());
        assert!(captured(Event::InputMethod(Ime::Commit("候".into()))));
        assert!(!captured(enter()));
        assert!(keys.pending());
        assert!(captured(key(
            Key::Character("a".into()),
            Code::KeyA,
            Modifiers::NONE,
            true
        )));
        assert!(captured(Event::InputMethod(Ime::Commit("迟到".into()))));
        keys.handled();
        assert!(captured(Event::InputMethod(Ime::Commit("补".into()))));
        assert_eq!(
            messages,
            ["模拟", "模拟候", "模拟候补"].map(|value| Message::Input(value.into()))
        );
    }

    #[test]
    fn control_click_restores_directed_selection_without_changing_query_or_committing_ime() {
        for label in ["Aa", ".*", "Reveal match"] {
            for touch in [false, true] {
                for (start, end) in [(2, 2), (1, 3), (3, 1)] {
                    let query = "aé👩‍💻z";
                    let value = Value::new(query);
                    let id = Id::new("find-test");
                    let mut element: Element<'_, Message, iced::Theme, HeadlessRenderer> = row![
                        input(
                            id.clone(),
                            query,
                            text_input("", query).width(200).on_input(Message::Input),
                            None,
                            true,
                        ),
                        button(label).width(60).on_press(Message::Toggle),
                    ]
                    .into();
                    let mut tree = Tree::new(element.as_widget());
                    let renderer = software_renderer();
                    let viewport = Rectangle::with_size(Size::new(400.0, 100.0));
                    let node = element.as_widget_mut().layout(
                        &mut tree,
                        &renderer,
                        &layout::Limits::new(Size::ZERO, viewport.size()),
                    );
                    state(&mut tree).focus();
                    state(&mut tree).select_range(start, end);
                    let before = state(&mut tree).cursor().state(&value);
                    let point = node.children()[1].bounds().center();
                    let mut messages = Vec::new();
                    let update =
                        |element: &mut Element<'_, Message, iced::Theme, HeadlessRenderer>,
                         tree: &mut Tree,
                         messages: &mut Vec<Message>,
                         event| {
                            element.as_widget_mut().update(
                                tree,
                                &event,
                                Layout::new(&node),
                                mouse::Cursor::Available(point),
                                &renderer,
                                &mut iced::advanced::clipboard::Null,
                                &mut Shell::new(messages),
                                &viewport,
                            );
                        };
                    update(
                        &mut element,
                        &mut tree,
                        &mut messages,
                        Event::InputMethod(iced::advanced::input_method::Event::Opened),
                    );
                    update(
                        &mut element,
                        &mut tree,
                        &mut messages,
                        Event::InputMethod(iced::advanced::input_method::Event::Preedit(
                            "候補".into(),
                            None,
                        )),
                    );
                    let press = if touch {
                        Event::Touch(iced::touch::Event::FingerPressed {
                            id: iced::touch::Finger(1),
                            position: point,
                        })
                    } else {
                        Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
                    };
                    update(&mut element, &mut tree, &mut messages, press);
                    // Pointer down must retain Iced's normal blur. No eager refocus
                    // or synthetic commit before the control is activated on release.
                    assert!(!state(&mut tree).is_focused());
                    assert!(messages.is_empty());
                    let release = if touch {
                        Event::Touch(iced::touch::Event::FingerLifted {
                            id: iced::touch::Finger(1),
                            position: point,
                        })
                    } else {
                        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                    };
                    update(&mut element, &mut tree, &mut messages, release);
                    assert_eq!(messages, [Message::Toggle]);
                    for _ in 0..2 {
                        element.as_widget_mut().operate(
                            &mut tree,
                            Layout::new(&node),
                            &renderer,
                            &mut Refocus::new(id.clone()),
                        );
                        assert!(state(&mut tree).is_focused());
                        assert_eq!(state(&mut tree).cursor().state(&value), before);
                        assert_eq!(messages, [Message::Toggle]);
                    }
                    update(
                        &mut element,
                        &mut tree,
                        &mut messages,
                        Event::InputMethod(iced::advanced::input_method::Event::Commit("X".into())),
                    );
                    let expected = if start == end {
                        "aéX👩‍💻z"
                    } else {
                        "aXz"
                    };
                    assert_eq!(messages, [Message::Toggle, Message::Input(expected.into())]);
                }
            }
        }
    }

    #[test]
    fn stale_refocus_leaves_another_editor_alone_when_find_is_covered_or_closed() {
        let renderer = software_renderer();
        let viewport = Rectangle::with_size(Size::new(430.0, 48.0));
        for (enabled, focused, target, expected) in [
            (true, true, "find", true),
            (false, true, "find", false),
            (true, false, "find", false),
            (true, true, "missing", false),
        ] {
            let editor: Element<'_, Message, iced::Theme, HeadlessRenderer> = input(
                Id::new("find"),
                "old",
                text_input("", "old").on_input(Message::Input),
                None,
                enabled,
            );
            let other = text_input("", "modal")
                .on_input(Message::Input)
                .id(Id::new("modal"));
            let mut fields: Element<'_, Message, iced::Theme, HeadlessRenderer> =
                row![editor, other].into();
            let mut tree = Tree::new(fields.as_widget());
            let node = fields.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, viewport.size()),
            );
            if !focused {
                fields.as_widget_mut().update(
                    &mut tree,
                    &Event::Window(iced::window::Event::Unfocused),
                    Layout::new(&node),
                    mouse::Cursor::Unavailable,
                    &renderer,
                    &mut iced::advanced::clipboard::Null,
                    &mut Shell::new(&mut Vec::new()),
                    &viewport,
                );
            }
            tree.children[1].state.downcast_mut::<InputState>().focus();
            let mut op: Box<dyn Operation> = Box::new(Refocus::new(Id::new(target)));
            loop {
                fields.as_widget_mut().operate(
                    &mut tree,
                    Layout::new(&node),
                    &renderer,
                    op.as_mut(),
                );
                if let operation::Outcome::Chain(next) = op.finish() {
                    op = next;
                } else {
                    break;
                }
            }
            assert_eq!(state(&mut tree).is_focused(), expected);
            assert_eq!(
                tree.children[1]
                    .state
                    .downcast_ref::<InputState>()
                    .is_focused(),
                !expected
            );
        }
    }

    #[test]
    fn ordinary_outside_click_and_other_focus_operations_are_unchanged() {
        let id = Id::new("find-test");
        let mut element: Element<'_, (), iced::Theme, HeadlessRenderer> = input(
            id.clone(),
            "draft",
            text_input("", "draft").width(100).on_input(|_| ()),
            None,
            true,
        );
        let mut tree = Tree::new(element.as_widget());
        let renderer = software_renderer();
        let viewport = Rectangle::with_size(Size::new(400.0, 100.0));
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, viewport.size()),
        );
        let input_state = |tree: &mut Tree| {
            tree.children[0]
                .state
                .downcast_mut::<InputState>()
                .is_focused()
        };
        element.as_widget_mut().operate(
            &mut tree,
            Layout::new(&node),
            &renderer,
            &mut operation::focusable::focus(id),
        );
        assert!(input_state(&mut tree));
        element.as_widget_mut().update(
            &mut tree,
            &Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            Layout::new(&node),
            mouse::Cursor::Available(iced::Point::new(300.0, 50.0)),
            &renderer,
            &mut iced::advanced::clipboard::Null,
            &mut Shell::new(&mut Vec::new()),
            &viewport,
        );
        assert!(!input_state(&mut tree));
        element.as_widget_mut().operate(
            &mut tree,
            Layout::new(&node),
            &renderer,
            &mut Refocus::new(Id::new("missing")),
        );
        assert!(!input_state(&mut tree));
    }

    #[test]
    fn only_find_control_handlers_request_cursor_preserving_refocus() {
        let source = include_str!("main.rs");
        for message in [
            "SearchToggleRegex",
            "SearchToggleCase",
            "SearchToggleWholeWord",
        ] {
            let handler = source
                .split_once(&format!("            Message::{message} => {{"))
                .unwrap()
                .1
                .split_once("\n            }")
                .unwrap()
                .0;
            assert!(handler.contains("if self.search.is_open"));
            assert!(!handler.contains("return "));
            assert!(
                handler.contains("post_update_task = find_focus::refocus(SEARCH_INPUT_ID.clone())")
            );
        }
        let update = source
            .split_once("    fn update_message(")
            .unwrap()
            .1
            .split_once("    /// Cache crops")
            .unwrap()
            .0;
        assert!(update.contains("let mut post_update_task = Task::none();"));
        let compact: String = update.split_whitespace().collect();
        assert!(compact.contains("self.refresh_kitty_handles();"));
        // Links follow the final pane geometry, including early returns from
        // update_message. All Find toggles must still reach that refresh.
        let owner = source
            .split_once("    fn update_owner(")
            .unwrap()
            .1
            .split_once("    fn legacy_organism_may_paint(")
            .unwrap()
            .0;
        let (_, after_dispatch) = owner.split_once("self.update_message(message)").unwrap();
        assert!(after_dispatch.contains("self.recompute_links();"));
        // Both the ordinary return and the image-budget wakeup batch retain
        // the exact focus task produced by the control handlers above.
        assert!(compact.ends_with("post_update_task}"));
        assert!(compact.contains("returnTask::batch([post_update_task,Task::perform("));

        let reveal = source
            .split_once("    fn reveal_hidden_search_match(")
            .unwrap()
            .1
            .split_once("    /// Route a keypress")
            .unwrap()
            .0;
        assert!(reveal.contains("find_focus::refocus(SEARCH_INPUT_ID.clone())"));
        let bar = source
            .split_once("    fn search_bar(&self)")
            .unwrap()
            .1
            .split_once("    fn search_replace_panel")
            .unwrap()
            .0;
        assert!(bar.contains("find_focus::input("));
    }
}

#[cfg(test)]
mod keyboard_cursor_tests {
    use super::*;
    use crate::test_renderer::{software_renderer, HeadlessRenderer, InputState};

    #[test]
    fn keyboard_reveal_refocus_preserves_unicode_caret_and_directed_selection() {
        let renderer = software_renderer();
        for (start, end) in [(2, 2), (1, 3), (3, 1)] {
            let query = "aé👩‍💻z";
            let value = Value::new(query);
            let id = Id::new("find-key-cursor");
            let mut element: Element<'_, bool, iced::Theme, HeadlessRenderer> = input(
                id.clone(),
                query,
                iced::widget::text_input("", query)
                    .width(200)
                    .on_input(|_| false),
                Some(Box::new(|event| reveal_chord(event).then_some(true))),
                true,
            );
            let mut tree = Tree::new(element.as_widget());
            let viewport = Rectangle::with_size(Size::new(300.0, 60.0));
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, viewport.size()),
            );
            let state = tree.children[0].state.downcast_mut::<InputState>();
            state.focus();
            state.select_range(start, end);
            let before = state.cursor().state(&value);
            let key = keyboard::Key::Named(keyboard::key::Named::Enter);
            let event = Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Enter),
                location: keyboard::Location::Standard,
                modifiers: keyboard::Modifiers::CTRL,
                text: None,
                repeat: false,
            });
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            element.as_widget_mut().update(
                &mut tree,
                &event,
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &viewport,
            );
            assert!(shell.is_event_captured());
            assert_eq!(messages, [true]);
            element.as_widget_mut().operate(
                &mut tree,
                Layout::new(&node),
                &renderer,
                &mut Refocus::new(id),
            );
            let state = tree.children[0].state.downcast_mut::<InputState>();
            assert!(state.is_focused());
            assert_eq!(state.cursor().state(&value), before);
            assert_eq!(messages, [true], "no synthetic query input or IME commit");
        }
    }
}
