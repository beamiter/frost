//! Saved project materials enter a one-use Eva review through the Workspace owner.
pub(crate) mod failure_archive;
use crate::{Frost, Message};
use companion_host::{ContextRef, WorkspaceContextPacket};
use jterm_core::agent_workspace::{
    ConversationId, WorkspaceClient, WorkspaceCommand, WorkspaceEvent, WorkspaceReply,
};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Proof {
    pub source: ConversationId,
    pub incarnation: String,
    pub cwd: String,
    pub mission_revision: u64,
    pub packet: WorkspaceContextPacket,
}

fn request(
    client: &mut WorkspaceClient,
    command: WorkspaceCommand,
) -> Result<WorkspaceReply, String> {
    let id = client.send(command)?;
    let deadline = Instant::now() + Duration::from_secs(18);
    while Instant::now() < deadline {
        for WorkspaceEvent::Reply { request_id, result } in client.poll() {
            if request_id == id {
                return result;
            }
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    Err("Workspace did not confirm these materials. Review again.".into())
}

pub(crate) fn read(
    source: ConversationId,
    revision: u64,
    context: &ContextRef,
    previous: Option<&Proof>,
) -> Result<Proof, String> {
    let project = context
        .project_id
        .clone()
        .ok_or("Choose this task's Workspace Mission as Eva's project first.")?;
    let mut client = WorkspaceClient::new();
    let WorkspaceReply::Native { snapshot, .. } = request(
        &mut client,
        WorkspaceCommand::InspectNative { id: source.clone() },
    )?
    else {
        return Err("Open a saved native task to review its materials.".into());
    };
    if snapshot.id != source || snapshot.ownership_locked {
        return Err("The selected task is unavailable.".into());
    }
    let WorkspaceReply::Mission { mission, .. } = request(
        &mut client,
        WorkspaceCommand::ReadMission {
            id: project.clone(),
        },
    )?
    else {
        return Err("The saved project is unavailable.".into());
    };
    let mission_revision = previous.map_or(mission.revision, |proof| proof.mission_revision);
    let cwd = snapshot.row().cwd;
    let WorkspaceReply::Context { context: saved } = request(
        &mut client,
        WorkspaceCommand::ReadReviewedContext {
            id: source.clone(),
            expected_revision: revision,
            expected_cwd: cwd.clone(),
            expected_mission: project.clone(),
            expected_mission_revision: mission_revision,
            expected_incarnation: snapshot.incarnation.clone(),
        },
    )?
    else {
        return Err("Workspace did not return the saved materials.".into());
    };
    let mut wire = serde_json::to_value(&saved).map_err(|_| "Cannot encode saved materials")?;
    wire["schema_version"] = serde_json::json!(1);
    wire["project_id"] = serde_json::json!(project);
    let packet: WorkspaceContextPacket =
        serde_json::from_value(wire).map_err(|_| "Cannot represent exact saved materials")?;
    if !packet.valid() {
        return Err("The saved materials exceed Eva's review limits.".into());
    }
    let proof = Proof {
        source,
        incarnation: snapshot.incarnation,
        cwd,
        mission_revision,
        packet,
    };
    if previous.is_some_and(|old| old != &proof) {
        return Err("Saved materials or project membership changed. Review again.".into());
    }
    Ok(proof)
}

impl Frost {
    pub(crate) fn review_workspace_with_eva(
        &mut self,
        source: ConversationId,
        submit: Option<String>,
    ) -> iced::Task<Message> {
        let result = (|| {
            let eva = self
                .eva
                .as_ref()
                .ok_or("Enable Eva before reviewing project materials.")?;
            if !self.focused
                || !eva.host.gate.admits_work_card()
                || !eva.host.gate.workspace_context_supported()
                || eva.dialogue_status.pending()
            {
                return Err("Eva is unavailable for this review.");
            }
            let context = eva
                .context
                .clone()
                .ok_or("Select the current Eva project first.")?;
            if self.workspace_selected_row().as_ref().map(|row| &row.id) != Some(&source) {
                return Err("The selected Workspace task changed.");
            }
            let saved = self
                .agent_sessions
                .context
                .draft()
                .filter(|saved| saved.conversation == source)
                .ok_or("Load saved task context first.")?;
            if self.agent_sessions.context.dirty() || saved.revision == 0 {
                return Err("Save or reload your context before reviewing it.");
            }
            let previous = if submit.is_some() {
                Some(
                    eva.workspace_source
                        .clone()
                        .filter(|p| p.source == source)
                        .ok_or("Review the saved materials again.")?,
                )
            } else {
                None
            };
            Ok((context, saved.revision, previous))
        })();
        let (context, revision, previous) = match result {
            Ok(v) => v,
            Err(e) => {
                self.push_toast(e, crate::ToastKind::Warning);
                return iced::Task::none();
            }
        };
        let generation = if let Some(eva) = self.eva.as_mut() {
            if eva.workspace_checking {
                return iced::Task::none();
            }
            if submit.is_none() {
                eva.discard_workspace();
            }
            eva.workspace_checking = true;
            eva.workspace_generation
        } else {
            return iced::Task::none();
        };
        let original = context.clone();
        let selected = source.clone();
        iced::Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    read(source, revision, &context, previous.as_ref())
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|result| result)
            },
            move |result| {
                Message::EvaWorkspacePrepared(
                    original.clone(),
                    selected.clone(),
                    submit.clone(),
                    generation,
                    result,
                )
            },
        )
    }
}

pub(crate) fn preview_text(packet: &WorkspaceContextPacket) -> String {
    let mut output = format!(
        "Project · {}\nConversation · {} · revision {}\n\nGoal\n{}\n\nCompleted\n{}\n\nRemaining\n{}\n\nConstraints\n{}",
        packet.project_id, packet.conversation, packet.revision, packet.goal,
        packet.completed, packet.remaining, packet.constraints,
    );
    for material in &packet.materials {
        output.push_str(&format!(
            "\n\n{} · {} · {:?}\n",
            material.label, material.id, material.kind
        ));
        if let Some(source) = &material.source {
            output.push_str(&format!(
                "Source · {} · {} · revision {}\n",
                source.conversation, source.event_id, source.revision
            ));
        } else {
            output.push_str("Authored material\n");
        }
        output.push_str(if material.truncated {
            "Coverage · source excerpt is truncated\n"
        } else {
            "Coverage · complete saved material\n"
        });
        output.push_str(&material.text);
    }
    output
}
