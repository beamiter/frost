//! Local desktop actions delegate session authorization and I/O to jwm-remote.
use crate::{terminal_remote::wire, Session, Tab};
use jterm_core::{host, review_input};
use std::ffi::OsStr;

pub(crate) enum Action<'a> {
    Manage(&'a str),
    Mirror,
}

impl<'a> Action<'a> {
    /// A right-click can target an inactive tab. A pane may also disappear
    /// while the menu is open, leaving its former index occupied by a new PTY.
    pub(crate) fn manage(tab: &Tab, sessions: &'a [Session], expected_id: usize) -> Option<Self> {
        let session = sessions.get(tab.focus)?;
        if session.id != expected_id
            || !tab.contains(tab.focus)
            || tab.private_title
            || session.managed_remote
            || session.transcript_read_only()
            || !session.view_attachment.attached()
        {
            return None;
        }
        Some(Self::Manage(session.phone.id()?))
    }

    pub(crate) fn prepare(
        self,
        path: Option<&OsStr>,
    ) -> Result<(&'static str, Vec<String>), &'static str> {
        let helper = host::find_executable_in("jwm-remote", path)
            .and_then(|path| path.into_os_string().into_string().ok())
            .filter(|program| review_input::validate(program).is_ok())
            .ok_or(
                "Install jwm-remote with shared session support in an absolute PATH directory.",
            )?;
        let mut argv = vec![helper, "terminal".into(), "session".into()];
        let label = match self {
            Self::Manage(pane) => {
                if !wire::valid_pane(pane) {
                    return Err("Invalid pane identifier. Reopen the tab menu.");
                }
                argv.extend(["manage".into(), pane.into()]);
                "Manage Shared Session"
            }
            Self::Mirror => {
                argv.extend(["mirror".into(), "--name".into(), "Frost".into()]);
                "Shared Session Mirror"
            }
        };
        Ok((label, argv))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn shared_session_actions_use_fixed_argv_and_only_absolute_executables() {
        let directory =
            std::env::temp_dir().join(format!("Frost session {}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let helper = directory.join("jwm-remote");
        let path = Some(directory.as_os_str());
        std::fs::write(&helper, "").unwrap();
        assert!(Action::Mirror.prepare(path).is_err());
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(Action::Mirror.prepare(Some(OsStr::new(":."))).is_err());
        let pane = "0123456789abcdef0123456789abcdef";
        assert!(Action::Manage("--all").prepare(path).is_err());
        assert!(Action::Manage("").prepare(path).is_err());
        let exe = helper.to_str().unwrap();
        assert_eq!(
            Action::Manage(pane).prepare(path).unwrap().1,
            [exe, "terminal", "session", "manage", pane]
        );
        assert_eq!(
            Action::Mirror.prepare(path).unwrap().1,
            [exe, "terminal", "session", "mirror", "--name", "Frost"]
        );
        std::fs::remove_dir_all(directory).unwrap();
    }
}
