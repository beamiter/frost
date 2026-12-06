//! Preflight a local Jsh archive record without posting or sending it.
use companion_host::WorkspaceContextPacket;
use jterm_core::agent_workspace::{ConversationId, review_archived_failure};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocalShell {
    pane: String,
    pid: i32,
    birth: u64,
    cwd: PathBuf,
}

impl LocalShell {
    // The caller must obtain pane and pid from the active, owned local PTY.
    pub(crate) fn observe(pane: &str, pid: i32) -> Option<Self> {
        if pane.is_empty() {
            return None;
        }
        let birth = process_birth(pid)?;
        let cwd = PathBuf::from(jterm_core::process::process_cwd(pid)?);
        (cwd.is_absolute()
            && cwd.canonicalize().ok().as_ref() == Some(&cwd)
            && process_birth(pid) == Some(birth))
        .then(|| Self { pane: pane.into(), pid, birth, cwd })
    }

    pub(crate) fn current(&self) -> bool {
        Self::observe(&self.pane, self.pid).as_ref() == Some(self)
    }
}

#[cfg(target_os = "linux")]
fn process_birth(pid: i32) -> Option<u64> {
    use std::io::Read;
    if pid <= 1 {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(format!("/proc/{pid}/stat"))
        .ok()?
        .take(16 * 1024 + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() > 16 * 1024 {
        return None;
    }
    text.get(text.rfind(')')? + 1..)?
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

#[cfg(not(target_os = "linux"))]
fn process_birth(_: i32) -> Option<u64> {
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArchiveSource {
    pub(crate) shell: LocalShell,
    pub(crate) project: String,
    pub(crate) conversation: ConversationId,
    pub(crate) revision: u64,
    pub(crate) reference: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArchiveProof {
    pub(crate) source: ArchiveSource,
    pub(crate) mission_revision: u64,
    pub(crate) packet: WorkspaceContextPacket,
}

pub(crate) fn read_archive(
    source: ArchiveSource,
    previous: Option<&ArchiveProof>,
) -> Result<ArchiveProof, String> {
    if previous.is_some_and(|p| p.source != source)
        || !source.shell.current()
        || source.project.trim().is_empty()
    {
        return Err("The active local shell or saved project changed. Review again.".into());
    }
    let reviewed = review_archived_failure(
        &source.project,
        source.conversation.clone(),
        source.revision,
        &source.shell.cwd,
        &source.reference,
        previous.map(|p| p.mission_revision),
    )?;
    if !source.shell.current() {
        return Err("The active local shell or directory changed. Review again.".into());
    }
    let mut wire = serde_json::to_value(reviewed.context).map_err(|_| "Cannot encode archive")?;
    wire["schema_version"] = serde_json::json!(1);
    wire["project_id"] = serde_json::json!(source.project);
    let packet: WorkspaceContextPacket =
        serde_json::from_value(wire).map_err(|_| "Cannot represent exact archived materials")?;
    if !packet.valid() {
        return Err("The archived materials exceed Eva's exact review limits.".into());
    }
    let proof = ArchiveProof { source, mission_revision: reviewed.mission_revision, packet };
    if previous.is_some_and(|old| old != &proof) {
        return Err("The archived material or Mission changed. Review again.".into());
    }
    Ok(proof)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn stale_shell_birth_or_directory_is_refused_before_archive_read() {
        let pid = i32::try_from(std::process::id()).unwrap();
        let local = LocalShell::observe("fixture-pane", pid).unwrap();
        assert!(local.current());
        assert!(LocalShell::observe("", pid).is_none());
        assert!(LocalShell::observe("fixture-pane", 0).is_none());

        let mut stale = local.clone();
        stale.birth = stale.birth.wrapping_add(1);
        assert!(!stale.current());
        let mut relocated = local;
        relocated.cwd.push("not-the-live-directory");
        assert!(!relocated.current());
        for shell in [stale, relocated] {
            assert_eq!(
                read_archive(
                    ArchiveSource {
                        shell,
                        project: "mission:fixture".into(),
                        conversation: ConversationId("fixture-conversation".into()),
                        revision: 1,
                        reference: "unused-by-stale-owner".into(),
                    },
                    None,
                ).unwrap_err(),
                "The active local shell or saved project changed. Review again."
            );
        }
    }
}
