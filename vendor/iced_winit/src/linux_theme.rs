//! Follow the desktop portal's color scheme on Linux.

use crate::core::theme::Mode;
use crate::futures::futures::{Stream, StreamExt, future, stream};
use std::sync::mpsc::Sender;
use zbus::{
    Connection, Message, OwnedVariant, Proxy, Variant, proxy::SignalStream,
};

const PATH: &str = "/org/freedesktop/portal/desktop";
const SETTINGS: &str = "org.freedesktop.portal.Settings";
const APPEARANCE: &str = "org.freedesktop.appearance";
const KEY: &str = "color-scheme";

pub(super) fn watch(startup: Sender<Mode>) -> impl Stream<Item = Mode> {
    stream::once(async move {
        let (initial, signals) = subscribe().await.unwrap_or_default();
        // One connection serves both startup and live updates. Yield the
        // initial value even if the window's startup deadline has passed.
        let _ = startup.send(initial);
        let mut previous = initial;
        let changes =
            stream::iter(signals).flatten().filter_map(move |message| {
                let changed =
                    setting_changed(&message).filter(|mode| *mode != previous);
                if let Some(mode) = changed {
                    previous = mode;
                }
                future::ready(changed)
            });
        stream::iter([initial]).chain(changes)
    })
    .flatten()
}

async fn subscribe() -> zbus::Result<(Mode, Option<SignalStream<'static>>)> {
    let connection = Connection::session().await?;
    let proxy = Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        PATH,
        SETTINGS,
    )
    .await?;
    // Subscribe before reading so changes during the request are queued.
    // A failed subscription still allows a one-time startup preference.
    let signals = proxy
        .receive_signal_with_args(
            "SettingChanged",
            &[(0, APPEARANCE), (1, KEY)],
        )
        .await
        .ok();
    let initial = proxy
        .call::<_, _, OwnedVariant>("Read", &(APPEARANCE, KEY))
        .await
        .ok()
        .as_deref()
        .map(mode)
        .unwrap_or_default();
    Ok((initial, signals))
}

fn setting_changed(message: &Message) -> Option<Mode> {
    let body = message.body();
    let (namespace, key, value): (&str, &str, Variant<'_>) =
        body.deserialize().ok()?;
    (namespace == APPEARANCE && key == KEY).then(|| mode(&value))
}

fn mode(value: &Variant<'_>) -> Mode {
    // Legacy Read wraps the value in an extra variant. SettingChanged
    // delivers the color-scheme value directly.
    let value = match value {
        Variant::Variant(inner) => inner.as_ref(),
        other => other,
    };
    match value {
        Variant::U32(1) => Mode::Dark,
        Variant::U32(2) => Mode::Light,
        _ => Mode::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_scheme_handles_legacy_read_and_unknown_preferences() {
        for (value, expected) in [
            (0, Mode::None),
            (1, Mode::Dark),
            (2, Mode::Light),
            (9, Mode::None),
        ] {
            let raw = Variant::U32(value);
            assert_eq!(mode(&raw), expected);
            assert_eq!(mode(&Variant::Variant(Box::new(raw))), expected);
        }
        assert_eq!(mode(&Variant::Bool(true)), Mode::None);
    }

    #[test]
    fn setting_changed_checks_both_fields_and_the_body_signature() {
        let signal = |namespace: &str, key: &str| {
            Message::signal(PATH, SETTINGS, "SettingChanged")
                .build(&(namespace, key, Variant::U32(2)))
                .unwrap()
        };
        assert_eq!(
            setting_changed(&signal(APPEARANCE, KEY)),
            Some(Mode::Light)
        );
        assert_eq!(setting_changed(&signal(APPEARANCE, "contrast")), None);
        assert_eq!(setting_changed(&signal("other", KEY)), None);
        let malformed = Message::signal(PATH, SETTINGS, "SettingChanged")
            .build(&(APPEARANCE, KEY, 1_u32))
            .unwrap();
        assert_eq!(setting_changed(&malformed), None);
    }
}
