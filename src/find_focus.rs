//! Restore Find keyboard focus without moving its caret or reversing selection.
use iced::advanced::text;
use iced::advanced::widget::{operation, Id, Operation};
use iced::advanced::widget::{tree, Tree};
use iced::advanced::{
    clipboard, layout, mouse, overlay, renderer, Clipboard, Layout, Shell, Widget,
};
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
    on_pointer_focus: Option<Box<Message>>,
    picker: Option<PickerKeys>,
    switcher: Option<SwitcherKeys>,
}

#[derive(Clone, Copy)]
pub(crate) enum PickerKeys {
    TerminalFind,
    // Preserve the key that opened this editor across the widget change.
    TerminalNumber(Option<keyboard::key::Physical>),
    PreviewFind,
    QuickSelect,
    Workflows,
    Commands,
    History,
    Blocks,
    Sessions { editing: bool },
}

/// Iced removes control characters before both on_input and on_paste. Mark
/// them first so a query validator can reject a joined path or exit code.
/// Even a final newline may land in the middle of an existing filter.
pub(crate) struct QueryClipboard<'a>(pub(crate) &'a mut dyn Clipboard);

impl Clipboard for QueryClipboard<'_> {
    fn read(&self, kind: clipboard::Kind) -> Option<String> {
        let text = self.0.read(kind)?;
        if text.contains(char::is_control) {
            Some(text.replace(char::is_control, "\u{fffd}"))
        } else {
            Some(text)
        }
    }

    fn write(&mut self, kind: clipboard::Kind, contents: String) {
        self.0.write(kind, contents);
    }
}

// Match the editor's paste binding so a released modifier never turns a
// held paste into a stream of text, even after the editor is dismissed.
pub(crate) fn is_editor_paste(key: &keyboard::Key, modifiers: keyboard::Modifiers) -> bool {
    modifiers.command()
        && !modifiers.alt()
        && matches!(key, keyboard::Key::Character(c) if c.eq_ignore_ascii_case("v"))
}

/// Before native NumLock metadata is available, Home/End and the arrows
/// can already be digits. Preserve base letters for Ctrl+Y and Ctrl+V.
pub(crate) fn shortcut_key<'a>(
    key: &'a keyboard::Key,
    modified: &'a keyboard::Key,
    location: keyboard::Location,
) -> &'a keyboard::Key {
    if location == keyboard::Location::Numpad {
        modified
    } else {
        key
    }
}

pub(crate) fn find_move(
    key: &keyboard::Key,
    modifiers: keyboard::Modifiers,
) -> Option<crate::search::FindMove> {
    use crate::search::FindMove;
    use keyboard::{key::Named, Key, Modifiers};
    match key {
        Key::Named(Named::F3) if modifiers.is_empty() || modifiers == Modifiers::SHIFT => {
            Some(FindMove::step(modifiers.shift()))
        }
        Key::Named(named) if modifiers == Modifiers::CTRL => match named {
            Named::Home => Some(FindMove::First),
            Named::End => Some(FindMove::Last),
            Named::ArrowUp => Some(FindMove::PreviousRow),
            Named::ArrowDown => Some(FindMove::NextRow),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn find_number_chord(key: &keyboard::Key, modifiers: keyboard::Modifiers) -> bool {
    modifiers == keyboard::Modifiers::ALT
        && matches!(key, keyboard::Key::Character(letter) if letter.eq_ignore_ascii_case("g"))
}

pub(crate) fn is_copy_key(key: &keyboard::Key) -> bool {
    matches!(key, keyboard::Key::Character(s) if s.eq_ignore_ascii_case("y"))
}

pub(crate) fn is_picker_copy_chord(key: &keyboard::Key, modifiers: keyboard::Modifiers) -> bool {
    // Blocks and History have no all-occurrences action.
    find_copy_chord(key, modifiers).is_some_and(|part| part != crate::search::FindCopy::Matches)
}

pub(crate) fn find_copy_chord(
    key: &keyboard::Key,
    modifiers: keyboard::Modifiers,
) -> Option<crate::search::FindCopy> {
    use crate::search::FindCopy;
    use keyboard::Modifiers;
    if !is_copy_key(key) {
        return None;
    }
    if modifiers == Modifiers::CTRL {
        Some(FindCopy::Match)
    } else if modifiers == (Modifiers::CTRL | Modifiers::SHIFT) {
        Some(FindCopy::Line)
    } else if modifiers == (Modifiers::CTRL | Modifiers::ALT) {
        Some(FindCopy::Rows)
    } else if modifiers == (Modifiers::CTRL | Modifiers::ALT | Modifiers::SHIFT) {
        Some(FindCopy::Matches)
    } else {
        None
    }
}

impl PickerKeys {
    fn routes(self, event: &keyboard::Event) -> bool {
        use keyboard::{key::Named, Key, Modifiers};
        let keyboard::Event::KeyPressed {
            key,
            modified_key,
            modifiers,
            ..
        } = event
        else {
            return false;
        };
        // Match the editor's logical key. With NumLock the same physical
        // Home/End/Insert keys can be digits, which still belong to the query.
        let edge = matches!(modified_key, Key::Named(Named::Home | Named::End));
        match self {
            Self::TerminalFind | Self::TerminalNumber(_) | Self::PreviewFind | Self::Commands => {
                false
            }
            Self::Workflows | Self::History | Self::Blocks => edge && *modifiers == Modifiers::CTRL,
            Self::QuickSelect => {
                // Preserve the base letter for Ctrl+M/U, but distinguish a
                // plain Insert from a NumLock-modified keypad zero.
                let key = if modifiers.is_empty() {
                    modified_key
                } else {
                    key
                };
                (edge && *modifiers == Modifiers::CTRL)
                    || crate::quick_select_panel::mark_key(key, *modifiers, 0).is_some()
            }
            // The bulk organizer keeps the query on screen but suspends
            // list navigation, so let the editor move its own caret.
            Self::Sessions { editing } => {
                !editing
                    && (edge
                        || (modifiers.control()
                            && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("l"))))
            }
        }
    }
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
    pub(crate) fn held(&self) -> Option<keyboard::key::Physical> {
        self.0
    }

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
    // After Alt+G keep the suffix of this Iced event batch on the ordered
    // WindowKey stream until the dedicated number editor is installed.
    number_handoff: bool,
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
    input_with_keys(id, value, content, shortcut, interaction_enabled, None)
}

/// File previews keep their own shortcuts while validating the original paste.
pub(crate) fn query_input<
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
    on_pointer_focus: Option<Message>,
) -> Element<'a, Message, Theme, Renderer> {
    Element::new(Input {
        id: id.clone(),
        value: Value::new(value),
        content: content.id(id).into(),
        shortcut,
        interaction_enabled,
        on_pointer_focus: on_pointer_focus.map(Box::new),
        picker: Some(PickerKeys::PreviewFind),
        switcher: None,
    })
}

pub(crate) fn input_with_keys<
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
    picker: Option<PickerKeys>,
) -> Element<'a, Message, Theme, Renderer> {
    Element::new(Input {
        id: id.clone(),
        value: Value::new(value),
        content: content.id(id).into(),
        shortcut,
        interaction_enabled,
        on_pointer_focus: None,
        picker,
        switcher: None,
    })
}

/// Keep list navigation on the same ordered keyboard stream as arrows and Enter.
pub(crate) fn picker_input<
    'a,
    Message: Clone + 'a,
    Theme: text_input::Catalog + 'a,
    Renderer: text::Renderer + 'a,
>(
    id: Id,
    value: &str,
    content: text_input::TextInput<'a, Message, Theme, Renderer>,
    mode: PickerKeys,
) -> Element<'a, Message, Theme, Renderer> {
    input_with_keys(id, value, content, None, true, Some(mode))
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
        on_pointer_focus: None,
        picker: None,
        switcher: Some(keys),
    })
}

impl<Message: Clone, Theme, Renderer: text::Renderer> Widget<Message, Theme, Renderer>
    for Input<'_, Message, Theme, Renderer>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<InputState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(InputState {
            number_handoff: false,
            shortcut_hold: match self.picker {
                Some(PickerKeys::TerminalNumber(key)) => ShortcutHold(key),
                _ => ShortcutHold::default(),
            },
            composition: Composition::Idle,
            window_focused: true,
        })
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(self.content.as_widget())]
    }
    fn diff(&self, tree: &mut Tree) {
        tree.state.downcast_mut::<InputState>().number_handoff = false;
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
        // These lists each have a single editor. A press on the pager or
        // scrollbar must not blur it, even if a key changes pages before
        // release and cancels the button action that would restore focus.
        // Leave the event uncaptured so the intended control still gets it.
        if owns_input
            && matches!(
                self.picker,
                Some(
                    PickerKeys::Workflows
                        | PickerKeys::Commands
                        | PickerKeys::QuickSelect
                        | PickerKeys::History
                )
            )
            && matches!(
                event,
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
                    | Event::Touch(iced::touch::Event::FingerPressed { .. })
            )
            && !cursor.is_over(layout.bounds())
        {
            return;
        }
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
                if self.switcher.is_some()
                    || self.picker.is_some_and(|mode| {
                        !matches!(
                            mode,
                            PickerKeys::TerminalFind
                                | PickerKeys::TerminalNumber(_)
                                | PickerKeys::PreviewFind
                        )
                    })
                    || matches!(event, Event::InputMethod(_))
                {
                    shell.capture_event();
                }
                return;
            }
        }
        if state.number_handoff {
            match event {
                Event::Keyboard(keyboard::Event::KeyPressed { repeat, .. }) => {
                    if *repeat {
                        shell.capture_event();
                    }
                    return;
                }
                Event::InputMethod(_) => {
                    shell.capture_event();
                    return;
                }
                _ => {}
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
        // The picker can refocus its editor before a copy or toggle key
        // repeats. Remember the physical key even if Ctrl is released
        // first, without taking a fresh press away from the active surface.
        if state.window_focused {
            if let (Some(mode), Event::Keyboard(event)) = (self.picker, event) {
                if state.shortcut_hold.consumes_repeat(event) && owns_input {
                    shell.capture_event();
                    return;
                }
                if let keyboard::Event::KeyPressed {
                    key,
                    modified_key,
                    physical_key,
                    location,
                    modifiers,
                    repeat,
                    ..
                } = event
                {
                    if matches!(
                        mode,
                        PickerKeys::TerminalFind | PickerKeys::TerminalNumber(_)
                    ) && owns_input
                        && is_editor_paste(key, *modifiers)
                    {
                        // Leave the original press with the child text editor:
                        // it knows the caret, selection and clipboard contents.
                        state.shortcut_hold.claim(*physical_key);
                        if *repeat || state.composition.owns_key() {
                            shell.capture_event();
                            return;
                        }
                    }
                    let hold = match mode {
                        // Keep copying in order with Enter and history navigation.
                        // Explicit pane bindings stay with the shortcut handler.
                        PickerKeys::TerminalFind | PickerKeys::TerminalNumber(_) => {
                            (find_number_chord(key, *modifiers)
                                || find_copy_chord(key, *modifiers).is_some()
                                || find_move(
                                    shortcut_key(key, modified_key, *location),
                                    *modifiers,
                                )
                                .is_some())
                                && self
                                    .shortcut
                                    .as_ref()
                                    .is_none_or(|route| route(event).is_none())
                        }
                        PickerKeys::Blocks => is_picker_copy_chord(key, *modifiers),
                        PickerKeys::History => {
                            (*modifiers == keyboard::Modifiers::ALT
                                && matches!(key, keyboard::Key::Character(c) if c.eq_ignore_ascii_case("d")))
                                || is_picker_copy_chord(key, *modifiers)
                                || (*modifiers == keyboard::Modifiers::CTRL
                                    && matches!(key, keyboard::Key::Character(c)
                                        if crate::history_picker::HistoryAction::ctrl_filter(c).is_some()))
                        }
                        PickerKeys::QuickSelect => {
                            matches!(key, keyboard::Key::Character(_)) && mode.routes(event)
                        }
                        _ => false,
                    };
                    if hold {
                        state.shortcut_hold.claim(*physical_key);
                        if owns_input && (*repeat || state.composition.owns_key()) {
                            shell.capture_event();
                        } else if owns_input
                            && matches!(mode, PickerKeys::TerminalFind)
                            && find_number_chord(key, *modifiers)
                        {
                            state.number_handoff = true;
                        }
                        // Leave fresh presses on the ordered stream with arrows.
                        return;
                    }
                }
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
                if self.picker.is_some_and(|mode| mode.routes(event)) {
                    // Publishing here would overtake earlier WindowKey events
                    // in the same batch. Only the IME should capture this press.
                    if state.composition.owns_key() {
                        shell.capture_event();
                    }
                    return;
                }
                if self.picker.is_none()
                    && self.shortcut.is_some()
                    && state.shortcut_hold.consumes_repeat(event)
                {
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
        let mut guarded;
        let clipboard: &mut dyn Clipboard = if self.switcher.is_some()
            || matches!(
                self.picker,
                Some(
                    PickerKeys::TerminalFind
                        | PickerKeys::TerminalNumber(_)
                        | PickerKeys::PreviewFind
                        | PickerKeys::History
                        | PickerKeys::Blocks
                        | PickerKeys::QuickSelect
                        | PickerKeys::Workflows
                        | PickerKeys::Commands
                )
            ) {
            guarded = QueryClipboard(clipboard);
            &mut guarded
        } else {
            clipboard
        };
        // A terminal click can transfer app-level shortcuts while Iced keeps
        // the caret. Reclaim them only on an editor press accepted by the child.
        let pointer_focus = self.on_pointer_focus.as_deref().filter(|_| {
            state.window_focused
                && !shell.is_event_captured()
                && match event {
                    Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                        cursor.is_over(layout.bounds()) && cursor.is_over(*viewport)
                    }
                    Event::Touch(iced::touch::Event::FingerPressed { position, .. }) => {
                        layout.bounds().contains(*position) && viewport.contains(*position)
                    }
                    _ => false,
                }
        });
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
        let owns_input =
            sync_input_ownership::<Renderer::Paragraph>(tree, self.interaction_enabled);
        if let Some(message) = pointer_focus.filter(|_| owns_input && shell.is_event_captured()) {
            shell.publish(message.clone());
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

    struct Paste(&'static str);

    impl Clipboard for Paste {
        fn read(&self, _: clipboard::Kind) -> Option<String> {
            Some(self.0.into())
        }
        fn write(&mut self, _: clipboard::Kind, _: String) {}
    }

    #[test]
    fn result_pickers_preserve_rejected_controls_through_iced_paste() {
        use keyboard::{key::Code, key::Physical, Key, Location, Modifiers};
        let renderer = software_renderer();
        let viewport = Rectangle::with_size(Size::new(320.0, 48.0));
        let results = Some(PickerKeys::History);
        for (mode, query, caret, paste, expected) in [
            (
                Some(PickerKeys::Blocks),
                "",
                0,
                "@exit:1\n0",
                "@exit:1\u{fffd}0",
            ),
            (results, "@exit:0", 6, "1\n", "@exit:1\u{fffd}0"),
            (
                results,
                "",
                0,
                "@cwd:\"/my\tproject\"",
                "@cwd:\"/my\u{fffd}project\"",
            ),
            (
                Some(PickerKeys::TerminalFind),
                "",
                0,
                "one\ntwo",
                "one\u{fffd}two",
            ),
            (
                Some(PickerKeys::PreviewFind),
                "",
                0,
                "one\ntwo",
                "one\u{fffd}two",
            ),
            (results, "", 0, "@目录树：“/my dir”", "@目录树：“/my dir”"),
            (
                Some(PickerKeys::Workflows),
                "",
                0,
                "tag:a\nb",
                "tag:a\u{fffd}b",
            ),
            (
                Some(PickerKeys::QuickSelect),
                "",
                0,
                "dir:a\nb",
                "dir:a\u{fffd}b",
            ),
            (
                Some(PickerKeys::Commands),
                "",
                0,
                "key:ctrl+sh\nift+f",
                "key:ctrl+sh\u{fffd}ift+f",
            ),
            (None, "", 0, "a\nb", "ab"),
        ] {
            let id = Id::new("paste-test");
            let field = text_input("", query).on_input(Message::Input);
            let mut element: Element<'_, Message, iced::Theme, HeadlessRenderer> = match mode {
                Some(keys) => picker_input(id, query, field, keys),
                None => input(id, query, field, None, true),
            };
            let mut tree = Tree::new(element.as_widget());
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, viewport.size()),
            );
            let state = tree.children[0].state.downcast_mut::<InputState>();
            state.focus();
            state.move_cursor_to(caret);
            let mut messages = Vec::new();
            for event in [
                keyboard::Event::ModifiersChanged(Modifiers::CTRL),
                keyboard::Event::KeyPressed {
                    key: Key::Character("v".into()),
                    modified_key: Key::Character("v".into()),
                    physical_key: Physical::Code(Code::KeyV),
                    location: Location::Standard,
                    modifiers: Modifiers::CTRL,
                    text: None,
                    repeat: false,
                },
            ] {
                element.as_widget_mut().update(
                    &mut tree,
                    &Event::Keyboard(event),
                    Layout::new(&node),
                    mouse::Cursor::Unavailable,
                    &renderer,
                    &mut Paste(paste),
                    &mut Shell::new(&mut messages),
                    &viewport,
                );
            }
            assert_eq!(messages, [Message::Input(expected.into())]);
        }
    }

    #[test]
    fn picker_toggles_keep_repeats_out_of_the_query_but_allow_fresh_text() {
        use keyboard::{key::Code, key::Physical, Key, Location, Modifiers};
        let renderer = software_renderer();
        let viewport = Rectangle::with_size(Size::new(320.0, 48.0));
        for (mode, letter, code) in [
            (PickerKeys::TerminalFind, "v", Code::KeyV),
            (PickerKeys::QuickSelect, "m", Code::KeyM),
            (PickerKeys::QuickSelect, "u", Code::KeyU),
            (PickerKeys::QuickSelect, "r", Code::KeyR),
            (PickerKeys::History, "t", Code::KeyT),
            (PickerKeys::History, "d", Code::KeyD),
            (PickerKeys::History, "o", Code::KeyO),
            (PickerKeys::History, "f", Code::KeyF),
            (PickerKeys::History, "e", Code::KeyE),
            (PickerKeys::History, "r", Code::KeyR),
            (PickerKeys::History, "u", Code::KeyU),
        ] {
            let mut element: Element<'_, Message, iced::Theme, HeadlessRenderer> = picker_input(
                Id::new("picker-toggle"),
                "",
                text_input("", "").on_input(Message::Input),
                mode,
            );
            let mut tree = Tree::new(element.as_widget());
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
                    &Event::Keyboard(event),
                    Layout::new(&node),
                    mouse::Cursor::Unavailable,
                    &renderer,
                    &mut iced::advanced::clipboard::Null,
                    &mut shell,
                    &viewport,
                );
                shell.is_event_captured()
            };
            let press = |modifiers: Modifiers, repeat| keyboard::Event::KeyPressed {
                key: Key::Character(letter.into()),
                modified_key: Key::Character(letter.into()),
                physical_key: Physical::Code(code),
                location: Location::Standard,
                modifiers,
                text: modifiers.is_empty().then(|| letter.into()),
                repeat,
            };
            captured(keyboard::Event::ModifiersChanged(Modifiers::CTRL));
            let paste = matches!(mode, PickerKeys::TerminalFind);
            assert_eq!(
                captured(press(Modifiers::CTRL, false)),
                paste,
                "The editor owns paste and WindowKey owns toggles"
            );
            assert!(captured(press(Modifiers::CTRL, true)));
            captured(keyboard::Event::ModifiersChanged(Modifiers::NONE));
            assert!(captured(press(Modifiers::NONE, true)));
            // A fresh press must work even if the key release was missed.
            assert!(captured(press(Modifiers::NONE, false)));
            if paste {
                // The null clipboard supplies a single empty paste.
                assert_eq!(messages.remove(0), Message::Input(String::new()));
            }
            assert_eq!(messages, [Message::Input(letter.into())]);
        }
    }

    #[test]
    fn find_number_field_adopts_the_opening_physical_key_but_accepts_a_fresh_press() {
        use keyboard::{
            key::{Code, Physical},
            Key, Location, Modifiers,
        };
        let renderer = software_renderer();
        let physical = Physical::Code(Code::KeyG);
        let mut element: Element<'_, Message, iced::Theme, HeadlessRenderer> = input_with_keys(
            Id::new("match-number"),
            "",
            text_input("", "").on_input(Message::Input),
            None,
            true,
            Some(PickerKeys::TerminalNumber(Some(physical))),
        );
        let mut tree = Tree::new(element.as_widget());
        let viewport = Rectangle::with_size(Size::new(220.0, 60.0));
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, viewport.size()),
        );
        tree.children[0].state.downcast_mut::<InputState>().focus();
        for repeat in [true, true, false] {
            let press = Event::Keyboard(keyboard::Event::KeyPressed {
                key: Key::Character("g".into()),
                modified_key: Key::Character("g".into()),
                location: Location::Standard,
                physical_key: physical,
                modifiers: Modifiers::NONE,
                repeat,
                text: Some("g".into()),
            });
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            element.as_widget_mut().update(
                &mut tree,
                &press,
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &renderer,
                &mut Paste(""),
                &mut shell,
                &viewport,
            );
            assert!(shell.is_event_captured());
            if repeat {
                assert!(messages.is_empty());
            } else {
                assert_eq!(messages, [Message::Input("g".into())]);
            }
        }
    }

    #[test]
    fn find_number_prefix_moves_only_the_rest_of_the_query_batch_to_window_key() {
        use keyboard::{
            key::{Code, Physical},
            Key, Location, Modifiers,
        };
        let renderer = software_renderer();
        let viewport = Rectangle::with_size(Size::new(340.0, 60.0));
        let press = |key: &'static str, modifiers: Modifiers, repeat| {
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: Key::Character(key.into()),
                modified_key: Key::Character(key.into()),
                location: Location::Standard,
                physical_key: Physical::Code(if key == "g" { Code::KeyG } else { Code::Digit3 }),
                modifiers,
                repeat,
                text: Some(key.into()),
            })
        };
        for claimed in [false, true] {
            let mut element: Element<'_, Message, iced::Theme, HeadlessRenderer> = input_with_keys(
                Id::new("query"),
                "",
                text_input("", "").on_input(Message::Input),
                Some(Box::new(move |event| match event {
                    keyboard::Event::KeyPressed { key, modifiers, .. }
                        if claimed && find_number_chord(key, *modifiers) =>
                    {
                        Some(Message::Toggle)
                    }
                    _ => None,
                })),
                true,
                Some(PickerKeys::TerminalFind),
            );
            let mut tree = Tree::new(element.as_widget());
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, viewport.size()),
            );
            tree.children[0].state.downcast_mut::<InputState>().focus();
            let mut messages = Vec::new();
            let mut send = |event| {
                let mut shell = Shell::new(&mut messages);
                element.as_widget_mut().update(
                    &mut tree,
                    &event,
                    Layout::new(&node),
                    mouse::Cursor::Unavailable,
                    &renderer,
                    &mut Paste(""),
                    &mut shell,
                    &viewport,
                );
                shell.is_event_captured()
            };
            assert!(send(press("3", Modifiers::NONE, false)));
            assert_eq!(send(press("g", Modifiers::ALT, false)), claimed);
            assert!(send(press("g", Modifiers::NONE, true)));
            assert_eq!(send(press("3", Modifiers::NONE, false)), claimed);
            if claimed {
                assert_eq!(
                    messages,
                    [
                        Message::Input("3".into()),
                        Message::Toggle,
                        Message::Input("33".into())
                    ]
                );
            } else {
                assert_eq!(messages, [Message::Input("3".into())]);
            }
        }
    }

    #[test]
    fn tab_switcher_editor_keeps_paste_and_ime_before_routing_return() {
        use iced::advanced::input_method::Event as Ime;
        use keyboard::{
            key::{Code, Named, Physical},
            Key, Location, Modifiers,
        };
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
                &mut Paste("模拟"),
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
    fn preview_query_reports_only_accepted_pointer_presses() {
        use iced::touch;
        let renderer = software_renderer();
        let viewport = Rectangle::with_size(Size::new(320.0, 48.0));
        let inside = iced::Point::new(15.0, 10.0);
        let outside = iced::Point::new(210.0, 10.0);
        let left = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        let touch = |position| {
            Event::Touch(touch::Event::FingerPressed {
                id: touch::Finger(1),
                position,
            })
        };
        for (enabled, notify) in [(true, true), (false, true), (true, false)] {
            let id = Id::new("preview-page");
            let mut element: Element<'_, Message, iced::Theme, HeadlessRenderer> = query_input(
                id.clone(),
                "12",
                text_input("", "12").width(100).on_input(Message::Input),
                None,
                enabled,
                notify.then_some(Message::Toggle),
            );
            let mut tree = Tree::new(element.as_widget());
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, viewport.size()),
            );
            element.as_widget_mut().operate(
                &mut tree,
                Layout::new(&node),
                &renderer,
                &mut operation::focusable::focus(id),
            );
            let mut send = |event: &Event, point, viewport: Rectangle| {
                let mut messages = Vec::new();
                element.as_widget_mut().update(
                    &mut tree,
                    event,
                    Layout::new(&node),
                    mouse::Cursor::Available(point),
                    &renderer,
                    &mut iced::advanced::clipboard::Null,
                    &mut Shell::new(&mut messages),
                    &viewport,
                );
                let focused = tree.children[0]
                    .state
                    .downcast_ref::<InputState>()
                    .is_focused();
                (focused, messages)
            };
            // Neither restoring focus nor a keyboard event claims app shortcuts.
            let key = Event::Keyboard(keyboard::Event::ModifiersChanged(keyboard::Modifiers::CTRL));
            assert_eq!(send(&key, inside, viewport), (true, vec![]));
            let right = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right));
            assert_eq!(send(&right, inside, viewport), (true, vec![]));
            assert_eq!(send(&left, outside, viewport), (false, vec![]));
            assert_eq!(send(&touch(inside), outside, viewport), (false, vec![]));

            let expected = if enabled && notify {
                vec![Message::Toggle]
            } else {
                vec![]
            };
            assert_eq!(send(&left, inside, viewport), (true, expected.clone()));
            let release = Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));
            assert_eq!(send(&release, inside, viewport), (true, vec![]));
            // A new press on an already focused field still restores app ownership.
            assert_eq!(send(&touch(inside), inside, viewport), (true, expected));
            assert!(send(&touch(outside), inside, viewport).1.is_empty());
            assert!(send(&left, inside, Rectangle::with_size(Size::ZERO))
                .1
                .is_empty());
            send(
                &Event::Window(iced::window::Event::Unfocused),
                inside,
                viewport,
            );
            assert!(send(&left, inside, viewport).1.is_empty());
            assert!(send(&touch(inside), inside, viewport).1.is_empty());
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
        assert!(bar.contains("find_focus::input_with_keys("));
        assert!(bar.contains("Some(find_focus::PickerKeys::TerminalFind)"));
    }
}

#[cfg(test)]
mod keyboard_cursor_tests {
    use super::*;
    use crate::test_renderer::{software_renderer, HeadlessRenderer, InputState};
    use keyboard::{
        key::{Code, Named},
        Key, Modifiers,
    };

    #[test]
    fn keyboard_reveal_refocus_preserves_unicode_caret_and_directed_selection() {
        check_cursor(
            None,
            Key::Named(Named::Enter),
            Code::Enter,
            Modifiers::CTRL,
            None,
        );
    }

    #[test]
    fn picker_edges_preserve_unicode_selection_only_for_exact_ctrl() {
        for picker in [
            PickerKeys::Workflows,
            PickerKeys::History,
            PickerKeys::QuickSelect,
        ] {
            let mode = Some(picker);
            for (named, code, edge) in [(Named::Home, Code::Home, 0), (Named::End, Code::End, 4)] {
                check_cursor(mode, Key::Named(named), code, Modifiers::CTRL, None);
                for mods in [Modifiers::NONE, Modifiers::CTRL | Modifiers::ALT] {
                    check_cursor(mode, Key::Named(named), code, mods, Some(edge));
                }
            }
        }
    }

    #[test]
    fn command_palette_edges_stay_with_the_editor() {
        for (named, code, edge) in [(Named::Home, Code::Home, 0), (Named::End, Code::End, 4)] {
            for mods in [Modifiers::NONE, Modifiers::CTRL] {
                check_cursor(
                    Some(PickerKeys::Commands),
                    Key::Named(named),
                    code,
                    mods,
                    Some(edge),
                );
            }
        }
    }

    #[test]
    fn session_picker_leaves_edges_and_ctrl_l_to_window_keys() {
        let mode = Some(PickerKeys::Sessions { editing: false });
        for (named, code) in [(Named::Home, Code::Home), (Named::End, Code::End)] {
            for mods in [Modifiers::NONE, Modifiers::SHIFT, Modifiers::CTRL] {
                check_cursor(mode, Key::Named(named), code, mods, None);
            }
        }
        check_cursor(
            mode,
            Key::Character("l".into()),
            Code::KeyL,
            Modifiers::CTRL,
            None,
        );
    }

    #[test]
    fn bulk_query_keeps_home_and_end_and_numpad_digits_stay_text() {
        for (named, code, digit, edge) in [
            (Named::Home, Code::Numpad7, "7", 0),
            (Named::End, Code::Numpad1, "1", 4),
        ] {
            check_cursor(
                Some(PickerKeys::Sessions { editing: true }),
                Key::Named(named),
                code,
                Modifiers::NONE,
                Some(edge),
            );
            let event = keyboard::Event::KeyPressed {
                key: Key::Named(named),
                modified_key: Key::Character(digit.into()),
                physical_key: keyboard::key::Physical::Code(code),
                location: keyboard::Location::Numpad,
                modifiers: Modifiers::NONE,
                text: Some(digit.into()),
                repeat: false,
            };
            assert!(!PickerKeys::Sessions { editing: false }.routes(&event));
        }
    }

    #[test]
    fn quick_select_routes_insert_but_leaves_keypad_zero_to_the_editor() {
        for (modified_key, text, routes) in [
            (Key::Named(Named::Insert), None, true),
            (Key::Character("0".into()), Some("0".into()), false),
        ] {
            let event = keyboard::Event::KeyPressed {
                key: Key::Named(Named::Insert),
                modified_key,
                physical_key: keyboard::key::Physical::Code(Code::Numpad0),
                location: keyboard::Location::Numpad,
                modifiers: Modifiers::NONE,
                text,
                repeat: false,
            };
            assert_eq!(PickerKeys::QuickSelect.routes(&event), routes);
        }
    }

    fn check_cursor(
        mode: Option<PickerKeys>,
        key: Key,
        code: Code,
        modifiers: Modifiers,
        editor_edge: Option<usize>,
    ) {
        let renderer = software_renderer();
        for (start, end) in [(2, 2), (1, 3), (3, 1)] {
            let query = "aé👩‍💻z";
            let value = Value::new(query);
            let id = Id::new("find-key-cursor");
            let content = iced::widget::text_input("", query)
                .width(200)
                .on_input(|_| false);
            let mut element: Element<'_, bool, iced::Theme, HeadlessRenderer> =
                if let Some(mode) = mode {
                    picker_input(id.clone(), query, content, mode)
                } else {
                    input(
                        id.clone(),
                        query,
                        content,
                        Some(Box::new(|event| reveal_chord(event).then_some(true))),
                        true,
                    )
                };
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
            let event = Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key.clone(),
                physical_key: keyboard::key::Physical::Code(code),
                location: keyboard::Location::Standard,
                modifiers,
                text: None,
                repeat: false,
            });
            let mut messages = Vec::new();
            let mut update = |tree: &mut Tree, event: &Event| {
                let mut shell = Shell::new(&mut messages);
                element.as_widget_mut().update(
                    tree,
                    event,
                    Layout::new(&node),
                    mouse::Cursor::Unavailable,
                    &renderer,
                    &mut iced::advanced::clipboard::Null,
                    &mut shell,
                    &viewport,
                );
                shell.is_event_captured()
            };
            if matches!(
                mode,
                Some(
                    PickerKeys::Workflows
                        | PickerKeys::Commands
                        | PickerKeys::QuickSelect
                        | PickerKeys::History
                )
            ) {
                for press in [
                    Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                    Event::Touch(iced::touch::Event::FingerPressed {
                        id: iced::touch::Finger(1),
                        position: iced::Point::new(260.0, 50.0),
                    }),
                ] {
                    assert!(!update(&mut tree, &press), "pager must receive the press");
                    let state = tree.children[0].state.downcast_ref::<InputState>();
                    assert!(state.is_focused());
                    assert_eq!(state.cursor().state(&value), before);
                }
            }
            let captured = update(&mut tree, &event);
            if mode.is_some() {
                assert_eq!(captured, editor_edge.is_some());
                let state = tree.children[0].state.downcast_ref::<InputState>();
                let expected = editor_edge.map_or(before, text_input::cursor::State::Index);
                assert_eq!(state.cursor().state(&value), expected);
                if !captured {
                    use iced::advanced::input_method::Event as Ime;
                    update(
                        &mut tree,
                        &Event::InputMethod(Ime::Preedit("候".into(), None)),
                    );
                    assert!(update(&mut tree, &event));
                    let state = tree.children[0].state.downcast_ref::<InputState>();
                    assert_eq!(state.cursor().state(&value), before);
                }
                assert!(messages.is_empty());
                continue;
            }
            assert!(captured);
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
