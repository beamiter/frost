//! 会话持久化：记录每个标签页的工作目录与活动索引，在重启后恢复。
//! 端口自 ember `session_persistence.rs`，精简为 frost 实际需要的字段。
use crate::recovery_report::RepairKind;
pub use crate::recovery_report::{PreservationOutcome, RecoveryReport};
pub use jterm_core::pty_instance_lock::InstanceLock;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{mpsc, Arc};
use std::time::Instant;

#[cfg(test)]
use jterm_core::snapshot_file;

/// 读取快照时的上限。一份快照最多 32 个会话（`MAX_RESTORED_SESSIONS`）的 cwd
/// 加每个标签页一棵窗格树，实测是几 KB，所以 1 MiB 留了三个数量级的余量。
/// 有上限本身才是重点：这个文件是启动时按配置路径读进来交给 serde_json 的，
/// 无上限的 `read_to_string` 会先把一个被撑大的文件整份读进内存，才有机会拒绝它。
const MAX_SNAPSHOT_BYTES: u64 = 1024 * 1024;
pub const MAX_RESTORED_SESSIONS: usize = 32;
const MAX_RESTORED_TABS: usize = MAX_RESTORED_SESSIONS;
const MAX_RESTORED_PANES_PER_TAB: usize = 12;
const MAX_RESTORED_LAYOUT_DEPTH: usize = 64;
const MAX_RESTORED_LAYOUT_NODES: usize = 64;
const MAX_RESTORED_CWD_BYTES: usize = 4096;

fn restored_cwd_is_unsafe(cwd: &str) -> bool {
    cwd.len() > MAX_RESTORED_CWD_BYTES
        || cwd.as_bytes().contains(&0)
        || cwd.chars().any(|character| {
            character.is_control()
                || jterm_core::review_input::is_visual_spoofing_character(character)
        })
}
/// 标签页自定义标题的上限。标题只是一行标签文字，不需要更多。
pub const MAX_RESTORED_TAB_TITLE_BYTES: usize = 256;

/// Bound the iced tab-rename field to the snapshot title envelope so a paste
/// cannot sit unbounded next to a 256-byte persisted label.
pub fn bound_tab_title_draft(raw: impl Into<String>) -> String {
    let mut bounded = String::new();
    for ch in raw.into().chars() {
        if ch.is_control() {
            continue;
        }
        let ch = if jterm_core::review_input::is_visual_spoofing_character(ch) {
            '\u{fffd}'
        } else {
            ch
        };
        if bounded.len().saturating_add(ch.len_utf8()) > MAX_RESTORED_TAB_TITLE_BYTES {
            break;
        }
        bounded.push(ch);
    }
    bounded
}

fn restored_tab_title_raw_is_invalid(title: &str) -> bool {
    title.len() > MAX_RESTORED_TAB_TITLE_BYTES
        || title.chars().any(|character| {
            character.is_control()
                || character == '\u{fffd}'
                || jterm_core::review_input::is_visual_spoofing_character(character)
        })
}

fn restored_tab_title_is_invalid(title: &str) -> bool {
    title.trim().is_empty() || restored_tab_title_raw_is_invalid(title)
}

/// Apply a rename only when the bounded draft is a persistable label.
/// Replacement characters stay in the iced field; they do not become the
/// snapshot title.
pub fn persistable_tab_title(raw: impl Into<String>) -> Option<String> {
    let cleaned = bound_tab_title_draft(raw).trim().to_string();
    (!restored_tab_title_is_invalid(&cleaned)).then_some(cleaned)
}

const MAX_RESTORED_AXIS_BYTES: usize = 10;
const MAX_LEGAL_RESTORED_TEXT_BYTES: usize = MAX_RESTORED_SESSIONS * MAX_RESTORED_CWD_BYTES
    + MAX_RESTORED_TABS * MAX_RESTORED_TAB_TITLE_BYTES
    + (MAX_RESTORED_TABS + 1) * (MAX_RESTORED_PANES_PER_TAB - 1) * MAX_RESTORED_AXIS_BYTES
    + MAX_RESTORED_AXIS_BYTES;
/// Every retained string is charged before ownership. This is deliberately
/// above the maximum legal v1/v2 snapshot, while still far below the file cap.
const MAX_RESTORED_TEXT_BYTES: usize = 160 * 1024;
const _: () = assert!(MAX_LEGAL_RESTORED_TEXT_BYTES <= MAX_RESTORED_TEXT_BYTES);

/// 单实例锁竞争的有界重试窗口：PTY 子进程在 fork 后会立即 close 继承来的锁
/// 描述符，但在上一个实例的 fork→exec 窗口内启动的新实例仍会短暂看到那份
/// 继承的 flock；直接失败会把这次无害的过渡误判成"已有实例在运行"。
const INSTANCE_LOCK_RETRY_WINDOW: std::time::Duration = std::time::Duration::from_millis(100);
const INSTANCE_LOCK_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(2);

/// `load` 的结果。必须把“没有快照”和“快照读不动”分开：后者的字节还在磁盘上，
/// 而恢复失败之后几秒内定时自动保存就会覆盖同一个路径，所以调用方要先隔离。
pub enum SnapshotLoad {
    /// 路径上没有快照（首次启动，或用户自己删了）。
    Missing,
    /// Boxed：快照本体比另外两个 variant 大一个数量级，而这个枚举在启动时
    /// 只会构造一次，多一次间接寻址换的是每个调用点都不用搬 240 字节。
    Loaded {
        snapshot: Box<SessionsSnapshot>,
        report: RecoveryReport,
        /// Exact bounded bytes kept until startup reference validation finishes.
        original: Option<String>,
    },
    /// 文件存在但读不出来或解析不了；字节仍在原处等待隔离。
    Unreadable(String),
}

/// Preserve exactly the bounded bytes consumed by this load, even if the
/// source pathname has since been replaced or removed. The existing publisher
/// validates the private parent, uses a no-replace destination, and fsyncs.
/// Never delete old backups or move the possibly changed live source here.
pub fn prepare_repaired_snapshot(
    path: &Path,
    report: &RecoveryReport,
    original: Option<&str>,
) -> PreservationOutcome {
    if report.is_empty() {
        return PreservationOutcome::Unchanged;
    }
    let Some(original) = original else {
        return PreservationOutcome::Blocked;
    };
    let Some(name) = path.file_name() else {
        return PreservationOutcome::Blocked;
    };
    let mut backup_name = name.to_os_string();
    backup_name.push(format!(".recovered-{}", uuid::Uuid::new_v4()));
    let backup = path.with_file_name(backup_name);
    match crate::persistence::write_new_private_file(
        &backup,
        original.as_bytes(),
        MAX_SNAPSHOT_BYTES,
    ) {
        Ok(()) => PreservationOutcome::Preserved,
        Err(_) => PreservationOutcome::Blocked,
    }
}

/// Local spawn directory and the identity of any completed-pane history.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SessionSnapshot {
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane_history_id: Option<uuid::Uuid>,
}

/// 分屏布局快照:重启后恢复分屏方向、各 pane 占比与对应的会话。
#[derive(Debug, Clone, Serialize)]
pub struct SplitSnapshot {
    /// "vertical"(左右)或 "horizontal"(上下)。
    pub mode: String,
    /// 每个 pane 的占比(与 `panes` 一一对应,总和约为 1)。
    /// 缺失或长度不符时恢复端回退为均分。
    #[serde(default)]
    pub ratios: Vec<f32>,
    /// 各 pane 对应的会话索引(指向 `sessions`)。
    pub panes: Vec<usize>,
    /// 拥有键盘焦点的 pane(索引进 `panes`)。
    pub focused: usize,
}

/// tmux 风格的递归分屏布局快照。`Leaf` 显示一个会话;`Split` 沿某轴划分若干
/// 子节点。旧的扁平 `SplitSnapshot` 仍可读取(见 `split` 字段),但新布局写入
/// 此字段以支持任意嵌套。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum PaneTreeSnapshot {
    /// 叶子:指向 `sessions` 的会话索引。
    Leaf { session: usize },
    /// 分裂:`axis` 为 "vertical"(左右)或 "horizontal"(上下)。
    Split {
        axis: String,
        #[serde(default)]
        ratios: Vec<f32>,
        children: Vec<PaneTreeSnapshot>,
    },
}

/// 一个标签页的窗格树快照。窗格归标签页所有，所以布局必须按标签页存。
#[derive(Debug, Clone, Serialize)]
pub struct TabSnapshot {
    pub tree: PaneTreeSnapshot,
    /// 该标签页中拥有键盘焦点的窗格所显示的会话索引。标签页标题、激活时
    /// 恢复的焦点都以它为准。
    #[serde(default)]
    pub focus: Option<usize>,
    /// 用户在右键菜单里改过的标签页标题。`None` 表示跟随焦点会话自己的标题。
    /// 旧快照没有这个字段，恢复为 `None`。
    #[serde(default)]
    pub title: Option<String>,
    /// 固定的标签页重启后仍固定，并排在最前。
    #[serde(default)]
    pub pinned: bool,
    /// 「重要」标记（多选模型）。
    #[serde(default)]
    pub marked: bool,
    /// Hide the real title in tab chrome while retaining it for later reveal.
    #[serde(default)]
    pub private_title: bool,
    /// The tab owns its presentation. Absent in older snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<crate::config::TerminalMode>,
}

/// 会话列表快照。
#[derive(Debug, Clone, Serialize)]
pub struct SessionsSnapshot {
    pub version: u32,
    pub sessions: Vec<SessionSnapshot>,
    #[serde(default)]
    pub active_index: Option<usize>,
    /// 旧的扁平分屏布局(单轴)。仅用于读取旧快照,新快照不再写入。
    #[serde(default)]
    pub split: Option<SplitSnapshot>,
    /// v1 的全局单棵布局树。仅用于读取旧快照并迁移成第一个标签页；新快照
    /// 仍会写出当前标签页的树，好让旧版本至少能开出用户最后看到的那组窗格。
    #[serde(default)]
    pub tree: Option<PaneTreeSnapshot>,
    /// v2：每个标签页一棵树。空表示旧快照，由 `tree` 迁移。
    #[serde(default)]
    pub tabs: Vec<TabSnapshot>,
    #[serde(default)]
    pub active_tab: Option<usize>,
}

/// The exact bounded bytes used both for change detection and publication.
/// Only a successful atomic write hands the string back to the save cache.
pub struct EncodedSnapshot {
    json: String,
    warnings: RecoveryReport,
}

impl EncodedSnapshot {
    pub fn json(&self) -> &str {
        &self.json
    }

    /// Keep the private atomic publisher: pane paths belong in a 0600 file
    /// under a 0700 directory, with both file and parent synced on replacement.
    pub fn save(self, path: &Path) -> std::io::Result<String> {
        for warning in self.warnings.messages() {
            log::warn!("[SessionPersistence] {warning}");
        }
        crate::persistence::write_snapshot_atomic(path, self.json.as_bytes(), MAX_SNAPSHOT_BYTES)?;
        Ok(self.json)
    }
}

/// At most one publisher per window. Keep the exact layout with the result
/// so pane history is only bound to a layout that actually reached disk.
pub(crate) struct PendingSave {
    pub path: std::path::PathBuf,
    pub snapshot: SessionsSnapshot,
    pub omitted: usize,
    result: mpsc::Receiver<std::io::Result<String>>,
}

impl PendingSave {
    pub fn start(
        owner: Arc<InstanceLock>,
        path: std::path::PathBuf,
        snapshot: SessionsSnapshot,
        encoded: EncodedSnapshot,
        omitted: usize,
    ) -> std::io::Result<Self> {
        let (sender, result) = mpsc::channel();
        let destination = path.clone();
        std::thread::Builder::new()
            .name("frost-session".into())
            .spawn(move || {
                // Keep exclusive ownership through rename and directory sync,
                // even if the window exits before the write completes.
                let saved = encoded.save(&destination);
                drop(owner);
                let _ = sender.send(saved);
            })?;
        Ok(Self {
            path,
            snapshot,
            omitted,
            result,
        })
    }

    /// Only shutdown supplies a deadline. Input and timer events never wait
    /// for a directory lock, a file sync or a worker thread to finish.
    pub fn poll(&self, deadline: Option<Instant>) -> Option<std::io::Result<String>> {
        if let Some(deadline) = deadline {
            match self
                .result
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(result) => return Some(result),
                Err(mpsc::RecvTimeoutError::Timeout) => return None,
                Err(mpsc::RecvTimeoutError::Disconnected) => {}
            }
        } else {
            match self.result.try_recv() {
                Ok(result) => return Some(result),
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
        }
        Some(Err(std::io::Error::other("session writer exited")))
    }
}

// ---------------------------------------------------------------------------
// Allocation-bounded snapshot decoding
// ---------------------------------------------------------------------------

/// State shared by the bounded seeds. The input file has its own byte cap, but
/// ordinary derived deserialization can still turn a compact JSON array into
/// thousands of Vec elements before `sanitize` gets a chance to truncate it.
#[derive(Clone, Copy)]
struct DecodeBudget {
    text: jterm_core::bounded_json::TextBudget,
    report: RecoveryReport,
    layout_failure: Option<RepairKind>,
}

impl DecodeBudget {
    fn new(text_bytes: usize) -> Self {
        Self {
            text: jterm_core::bounded_json::TextBudget::new(text_bytes),
            report: RecoveryReport::default(),
            layout_failure: None,
        }
    }

    fn charge_text<E: serde::de::Error>(
        &mut self,
        field: &'static str,
        bytes: usize,
    ) -> Result<(), E> {
        self.text.charge(field, bytes)
    }

    /// Roll back discarded fields and owned-text charges, then account for
    /// exactly one whole-object discard, with its observed resource reason.
    fn discard(&mut self, before: Self, fallback: RepairKind) {
        let reason = self.layout_failure.unwrap_or(fallback);
        *self = before;
        self.report.add(reason, 1);
    }
}

#[derive(Clone, Copy)]
enum SnapshotField {
    Version,
    Sessions,
    ActiveIndex,
    Split,
    Tree,
    Tabs,
    ActiveTab,
    Cwd,
    PaneHistoryId,
    Mode,
    Ratios,
    Panes,
    Focused,
    Kind,
    Session,
    Axis,
    Children,
    Focus,
    Title,
    Pinned,
    Marked,
    PrivateTitle,
    Presentation,
    Unknown,
}

impl<'de> Deserialize<'de> for SnapshotField {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_identifier(SnapshotFieldVisitor)
    }
}

struct SnapshotFieldVisitor;

impl serde::de::Visitor<'_> for SnapshotFieldVisitor {
    type Value = SnapshotField;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a session snapshot field name")
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(match value {
            "version" => SnapshotField::Version,
            "sessions" => SnapshotField::Sessions,
            "active_index" => SnapshotField::ActiveIndex,
            "split" => SnapshotField::Split,
            "tree" => SnapshotField::Tree,
            "tabs" => SnapshotField::Tabs,
            "active_tab" => SnapshotField::ActiveTab,
            "cwd" => SnapshotField::Cwd,
            "pane_history_id" => SnapshotField::PaneHistoryId,
            "mode" => SnapshotField::Mode,
            "ratios" => SnapshotField::Ratios,
            "panes" => SnapshotField::Panes,
            "focused" => SnapshotField::Focused,
            "kind" => SnapshotField::Kind,
            "session" => SnapshotField::Session,
            "axis" => SnapshotField::Axis,
            "children" => SnapshotField::Children,
            "focus" => SnapshotField::Focus,
            "title" => SnapshotField::Title,
            "pinned" => SnapshotField::Pinned,
            "marked" => SnapshotField::Marked,
            "private_title" => SnapshotField::PrivateTitle,
            "presentation" => SnapshotField::Presentation,
            _ => SnapshotField::Unknown,
        })
    }
}

/// A nullable cwd that is validated while still borrowed. Invalid cwd values
/// retain the old sanitizer behaviour: discard only that field and keep the
/// session.
struct CwdSeed<'a> {
    budget: &'a mut DecodeBudget,
}

impl<'de> serde::de::DeserializeSeed<'de> for CwdSeed<'_> {
    type Value = Option<String>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_option(self)
    }
}

impl<'de> serde::de::Visitor<'de> for CwdSeed<'_> {
    type Value = Option<String>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("null or a bounded working directory")
    }

    fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_some<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_str(CwdValueVisitor {
            budget: self.budget,
        })
    }
}

struct CwdValueVisitor<'a> {
    budget: &'a mut DecodeBudget,
}

impl serde::de::Visitor<'_> for CwdValueVisitor<'_> {
    type Value = Option<String>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "a working directory of at most {MAX_RESTORED_CWD_BYTES} bytes"
        )
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        if restored_cwd_is_unsafe(value) {
            self.budget.report.add(RepairKind::InvalidCwd, 1);
            return Ok(None);
        }
        self.budget.charge_text::<E>("cwd", value.len())?;
        Ok(Some(value.to_owned()))
    }

    fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
        self.visit_str(&value)
    }
}

struct SessionSeed<'a> {
    budget: &'a mut DecodeBudget,
}

impl<'de> serde::de::DeserializeSeed<'de> for SessionSeed<'_> {
    type Value = SessionSnapshot;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> serde::de::Visitor<'de> for SessionSeed<'_> {
    type Value = SessionSnapshot;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a bounded terminal session")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        use serde::de::Error as _;

        let mut cwd: Option<Option<String>> = None;
        let mut pane_history_id = jterm_core::bounded_json::DeferredRawField::default();
        while let Some(key) = map.next_key::<SnapshotField>()? {
            match key {
                SnapshotField::Cwd => {
                    if cwd.is_some() {
                        return Err(A::Error::duplicate_field("cwd"));
                    }
                    cwd = Some(map.next_value_seed(CwdSeed {
                        budget: self.budget,
                    })?);
                }
                SnapshotField::PaneHistoryId => pane_history_id.read(&mut map)?,
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        let id = match pane_history_id.optional::<serde_json::Error>("pane_history_id") {
            Ok(None) => Ok(None),
            Ok(Some(value)) => serde_json::from_str::<Option<uuid::Uuid>>(value.get()),
            Err(error) => Err(error),
        };
        let pane_history_id = match id {
            Ok(None) => None,
            Ok(Some(id)) if !id.is_nil() => Some(id),
            _ => {
                self.budget.report.add(RepairKind::InvalidPaneHistory, 1);
                None
            }
        };
        Ok(SessionSnapshot {
            cwd: cwd.unwrap_or(None),
            pane_history_id,
        })
    }
}

struct SessionsSeed<'a> {
    budget: &'a mut DecodeBudget,
}

impl<'de> serde::de::DeserializeSeed<'de> for SessionsSeed<'_> {
    type Value = Vec<SessionSnapshot>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> serde::de::Visitor<'de> for SessionsSeed<'_> {
    type Value = Vec<SessionSnapshot>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "at most {MAX_RESTORED_SESSIONS} sessions")
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let budget = self.budget;
        let mut sessions = Vec::with_capacity(
            seq.size_hint()
                .unwrap_or(MAX_RESTORED_SESSIONS)
                .min(MAX_RESTORED_SESSIONS),
        );
        while sessions.len() < MAX_RESTORED_SESSIONS {
            let Some(session) = seq.next_element_seed(SessionSeed {
                budget: &mut *budget,
            })?
            else {
                return Ok(sessions);
            };
            sessions.push(session);
        }
        while seq.next_element_seed(DiscardSessionSeed)?.is_some() {
            budget.report.add(RepairKind::ExtraSessions, 1);
        }
        Ok(sessions)
    }
}

/// Validate sessions beyond the retained prefix without allocating their cwd.
/// Derived Serde used to reject a scalar or a duplicate/wrong-typed known field
/// even in session 33, so truncation must not silently broaden the schema.
struct DiscardSessionSeed;

impl<'de> serde::de::DeserializeSeed<'de> for DiscardSessionSeed {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> serde::de::Visitor<'de> for DiscardSessionSeed {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a terminal session")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        use serde::de::Error as _;

        let mut saw_cwd = false;
        while let Some(key) = map.next_key::<SnapshotField>()? {
            match key {
                SnapshotField::Cwd => {
                    if saw_cwd {
                        return Err(A::Error::duplicate_field("cwd"));
                    }
                    saw_cwd = true;
                    map.next_value_seed(DiscardOptionalStringSeed)?;
                }
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

struct DiscardOptionalStringSeed;

impl<'de> serde::de::DeserializeSeed<'de> for DiscardOptionalStringSeed {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_option(self)
    }
}

impl<'de> serde::de::Visitor<'de> for DiscardOptionalStringSeed {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("null or a string")
    }

    fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(())
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(())
    }

    fn visit_some<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_str(DiscardStringVisitor)
    }
}

struct DiscardStringVisitor;

impl serde::de::Visitor<'_> for DiscardStringVisitor {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a string")
    }

    fn visit_str<E: serde::de::Error>(self, _value: &str) -> Result<Self::Value, E> {
        Ok(())
    }
}

use jterm_core::bounded_json::DeferredRawField;

struct RawSessionsSnapshot<'de> {
    version: u32,
    sessions: &'de serde_json::value::RawValue,
    active_index: Option<usize>,
    split: Option<&'de serde_json::value::RawValue>,
    tree: Option<&'de serde_json::value::RawValue>,
    tabs: Option<&'de serde_json::value::RawValue>,
    active_tab: Option<usize>,
}

struct RawSessionsSeed;

impl<'de> serde::de::DeserializeSeed<'de> for RawSessionsSeed {
    type Value = RawSessionsSnapshot<'de>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> serde::de::Visitor<'de> for RawSessionsSeed {
    type Value = RawSessionsSnapshot<'de>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a versioned sessions snapshot")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        use serde::de::Error as _;

        let mut version = None;
        let mut sessions = DeferredRawField::default();
        let mut active_index: Option<Option<usize>> = None;
        let mut split = DeferredRawField::default();
        let mut tree = DeferredRawField::default();
        let mut tabs = DeferredRawField::default();
        let mut active_tab: Option<Option<usize>> = None;
        while let Some(key) = map.next_key::<SnapshotField>()? {
            match key {
                SnapshotField::Version => {
                    if version.is_some() {
                        return Err(A::Error::duplicate_field("version"));
                    }
                    let decoded = map.next_value::<u32>()?;
                    if !(1..=2).contains(&decoded) {
                        return Err(A::Error::custom(format_args!(
                            "unsupported session snapshot version {decoded}"
                        )));
                    }
                    version = Some(decoded);
                }
                SnapshotField::Sessions => sessions.read(&mut map)?,
                SnapshotField::ActiveIndex => {
                    if active_index.is_some() {
                        return Err(A::Error::duplicate_field("active_index"));
                    }
                    active_index = Some(map.next_value::<Option<usize>>()?);
                }
                SnapshotField::Split => split.read(&mut map)?,
                SnapshotField::Tree => tree.read(&mut map)?,
                SnapshotField::Tabs => tabs.read(&mut map)?,
                SnapshotField::ActiveTab => {
                    if active_tab.is_some() {
                        return Err(A::Error::duplicate_field("active_tab"));
                    }
                    active_tab = Some(map.next_value::<Option<usize>>()?);
                }
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        Ok(RawSessionsSnapshot {
            version: version.ok_or_else(|| A::Error::missing_field("version"))?,
            sessions: sessions.required::<A::Error>("sessions")?,
            active_index: active_index.unwrap_or(None),
            split: split.optional::<A::Error>("split")?,
            tree: tree.optional::<A::Error>("tree")?,
            tabs: tabs.optional::<A::Error>("tabs")?,
            active_tab: active_tab.unwrap_or(None),
        })
    }
}

struct AxisSeed<'a> {
    budget: &'a mut DecodeBudget,
    field: &'static str,
}

impl<'de> serde::de::DeserializeSeed<'de> for AxisSeed<'_> {
    type Value = String;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl serde::de::Visitor<'_> for AxisSeed<'_> {
    type Value = String;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("'vertical' or 'horizontal'")
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        if !matches!(value, "vertical" | "horizontal") {
            return Err(E::unknown_variant(value, &["vertical", "horizontal"]));
        }
        self.budget.charge_text::<E>(self.field, value.len())?;
        Ok(value.to_owned())
    }

    fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
        self.visit_str(&value)
    }
}

struct RatiosSeed<'a> {
    budget: &'a mut DecodeBudget,
}

impl<'de> serde::de::DeserializeSeed<'de> for RatiosSeed<'_> {
    type Value = Vec<f32>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> serde::de::Visitor<'de> for RatiosSeed<'_> {
    type Value = Vec<f32>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "at most {MAX_RESTORED_PANES_PER_TAB} retained pane ratios"
        )
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut ratios = Vec::with_capacity(
            seq.size_hint()
                .unwrap_or(MAX_RESTORED_PANES_PER_TAB)
                .min(MAX_RESTORED_PANES_PER_TAB),
        );
        while ratios.len() < MAX_RESTORED_PANES_PER_TAB {
            let Some(ratio) = seq.next_element::<f32>()? else {
                return Ok(ratios);
            };
            ratios.push(ratio);
        }
        // The old sanitizer silently truncated surplus ratios to the pane
        // count. Preserve that compatibility without constructing them.
        while seq.next_element::<f32>()?.is_some() {
            self.budget.report.add(RepairKind::LayoutAdjusted, 1);
        }
        Ok(ratios)
    }
}

struct PanesSeed<'a> {
    budget: &'a mut DecodeBudget,
}

impl<'de> serde::de::DeserializeSeed<'de> for PanesSeed<'_> {
    type Value = Vec<usize>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> serde::de::Visitor<'de> for PanesSeed<'_> {
    type Value = Vec<usize>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "at most {MAX_RESTORED_PANES_PER_TAB} pane indexes"
        )
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        use serde::de::Error as _;

        let mut panes = Vec::with_capacity(
            seq.size_hint()
                .unwrap_or(MAX_RESTORED_PANES_PER_TAB)
                .min(MAX_RESTORED_PANES_PER_TAB),
        );
        while panes.len() < MAX_RESTORED_PANES_PER_TAB {
            let Some(pane) = seq.next_element::<usize>()? else {
                return Ok(panes);
            };
            panes.push(pane);
        }
        if seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
            self.budget.layout_failure = Some(RepairKind::LayoutPanes);
            return Err(A::Error::custom(format_args!(
                "legacy split exceeds its {MAX_RESTORED_PANES_PER_TAB}-pane limit"
            )));
        }
        Ok(panes)
    }
}

struct SplitSeed<'a> {
    budget: &'a mut DecodeBudget,
}

impl<'de> serde::de::DeserializeSeed<'de> for SplitSeed<'_> {
    type Value = SplitSnapshot;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> serde::de::Visitor<'de> for SplitSeed<'_> {
    type Value = SplitSnapshot;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a bounded legacy split layout")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        use serde::de::Error as _;

        let mut mode = None;
        let mut ratios = None;
        let mut panes = None;
        let mut focused = None;
        while let Some(key) = map.next_key::<SnapshotField>()? {
            match key {
                SnapshotField::Mode => {
                    if mode.is_some() {
                        return Err(A::Error::duplicate_field("mode"));
                    }
                    mode = Some(map.next_value_seed(AxisSeed {
                        budget: self.budget,
                        field: "legacy split mode",
                    })?);
                }
                SnapshotField::Ratios => {
                    if ratios.is_some() {
                        return Err(A::Error::duplicate_field("ratios"));
                    }
                    ratios = Some(map.next_value_seed(RatiosSeed {
                        budget: self.budget,
                    })?);
                }
                SnapshotField::Panes => {
                    if panes.is_some() {
                        return Err(A::Error::duplicate_field("panes"));
                    }
                    panes = Some(map.next_value_seed(PanesSeed {
                        budget: self.budget,
                    })?);
                }
                SnapshotField::Focused => {
                    if focused.is_some() {
                        return Err(A::Error::duplicate_field("focused"));
                    }
                    focused = Some(map.next_value::<usize>()?);
                }
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        Ok(SplitSnapshot {
            mode: mode.ok_or_else(|| A::Error::missing_field("mode"))?,
            ratios: ratios.unwrap_or_default(),
            panes: panes.ok_or_else(|| A::Error::missing_field("panes"))?,
            focused: focused.ok_or_else(|| A::Error::missing_field("focused"))?,
        })
    }
}

#[derive(Clone, Copy)]
enum TreeKind {
    Leaf,
    Split,
}

struct TreeKindSeed;

impl<'de> serde::de::DeserializeSeed<'de> for TreeKindSeed {
    type Value = TreeKind;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl serde::de::Visitor<'_> for TreeKindSeed {
    type Value = TreeKind;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("'leaf' or 'split'")
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        match value {
            "leaf" => Ok(TreeKind::Leaf),
            "split" => Ok(TreeKind::Split),
            other => Err(E::unknown_variant(other, &["leaf", "split"])),
        }
    }
}

struct TreeBudget {
    nodes: usize,
    leaves: usize,
}

impl TreeBudget {
    fn new() -> Self {
        Self {
            nodes: 0,
            leaves: 0,
        }
    }
}

struct RawTreeNode<'de> {
    kind: TreeKind,
    session: DeferredRawField<'de>,
    axis: DeferredRawField<'de>,
    ratios: DeferredRawField<'de>,
    children: DeferredRawField<'de>,
}

struct RawTreeNodeSeed;

impl<'de> serde::de::DeserializeSeed<'de> for RawTreeNodeSeed {
    type Value = RawTreeNode<'de>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> serde::de::Visitor<'de> for RawTreeNodeSeed {
    type Value = RawTreeNode<'de>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a bounded pane-tree node")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        use serde::de::Error as _;

        let mut kind = None;
        let mut session = DeferredRawField::default();
        let mut axis = DeferredRawField::default();
        let mut ratios = DeferredRawField::default();
        let mut children = DeferredRawField::default();
        while let Some(key) = map.next_key::<SnapshotField>()? {
            match key {
                SnapshotField::Kind => {
                    if kind.is_some() {
                        return Err(A::Error::duplicate_field("kind"));
                    }
                    kind = Some(map.next_value_seed(TreeKindSeed)?);
                }
                SnapshotField::Session => session.read(&mut map)?,
                SnapshotField::Axis => axis.read(&mut map)?,
                SnapshotField::Ratios => ratios.read(&mut map)?,
                SnapshotField::Children => children.read(&mut map)?,
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }

        Ok(RawTreeNode {
            kind: kind.ok_or_else(|| A::Error::missing_field("kind"))?,
            session,
            axis,
            ratios,
            children,
        })
    }
}

struct RawChildrenSeed<'a> {
    budget: &'a mut DecodeBudget,
}

impl<'de> serde::de::DeserializeSeed<'de> for RawChildrenSeed<'_> {
    type Value = Vec<&'de serde_json::value::RawValue>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> serde::de::Visitor<'de> for RawChildrenSeed<'_> {
    type Value = Vec<&'de serde_json::value::RawValue>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "at most {MAX_RESTORED_PANES_PER_TAB} pane-tree children"
        )
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        use serde::de::Error as _;

        let mut children = Vec::with_capacity(
            seq.size_hint()
                .unwrap_or(MAX_RESTORED_PANES_PER_TAB)
                .min(MAX_RESTORED_PANES_PER_TAB),
        );
        while children.len() < MAX_RESTORED_PANES_PER_TAB {
            let Some(raw) = seq.next_element::<&'de serde_json::value::RawValue>()? else {
                return Ok(children);
            };
            children.push(raw);
        }
        if seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
            self.budget.layout_failure = Some(RepairKind::LayoutPanes);
            return Err(A::Error::custom(format_args!(
                "pane split exceeds its {MAX_RESTORED_PANES_PER_TAB}-child limit"
            )));
        }
        Ok(children)
    }
}

fn decode_axis(
    raw: &serde_json::value::RawValue,
    budget: &mut DecodeBudget,
    field: &'static str,
) -> Result<String, serde_json::Error> {
    let mut deserializer = serde_json::Deserializer::from_str(raw.get());
    let axis =
        serde::de::DeserializeSeed::deserialize(AxisSeed { budget, field }, &mut deserializer)?;
    deserializer.end()?;
    drop(deserializer);
    Ok(axis)
}

fn decode_ratios(
    raw: &serde_json::value::RawValue,
    budget: &mut DecodeBudget,
) -> Result<Vec<f32>, serde_json::Error> {
    let mut deserializer = serde_json::Deserializer::from_str(raw.get());
    let ratios = serde::de::DeserializeSeed::deserialize(RatiosSeed { budget }, &mut deserializer)?;
    deserializer.end()?;
    drop(deserializer);
    Ok(ratios)
}

fn decode_raw_children<'a>(
    raw: &'a serde_json::value::RawValue,
    budget: &mut DecodeBudget,
) -> Result<Vec<&'a serde_json::value::RawValue>, serde_json::Error> {
    let mut deserializer = serde_json::Deserializer::from_str(raw.get());
    let children =
        serde::de::DeserializeSeed::deserialize(RawChildrenSeed { budget }, &mut deserializer)?;
    deserializer.end()?;
    drop(deserializer);
    Ok(children)
}

fn decode_tree_node(
    raw: &serde_json::value::RawValue,
    budget: &mut DecodeBudget,
    tree_budget: &mut TreeBudget,
    depth: usize,
) -> Result<PaneTreeSnapshot, serde_json::Error> {
    if depth > MAX_RESTORED_LAYOUT_DEPTH {
        budget.layout_failure = Some(RepairKind::LayoutDepth);
        return Err(<serde_json::Error as serde::de::Error>::custom(
            format_args!("pane tree exceeds its {MAX_RESTORED_LAYOUT_DEPTH}-level depth limit"),
        ));
    }
    if tree_budget.nodes >= MAX_RESTORED_LAYOUT_NODES {
        budget.layout_failure = Some(RepairKind::LayoutNodes);
        return Err(<serde_json::Error as serde::de::Error>::custom(
            format_args!("pane tree exceeds its {MAX_RESTORED_LAYOUT_NODES}-node limit"),
        ));
    }
    tree_budget.nodes += 1;

    // Finish and drop this parser before following any child. serde_json keeps
    // a scratch buffer while skipping RawValue contents; recursing from inside
    // the visitor would retain one near-file-sized buffer per ancestor.
    let mut deserializer = serde_json::Deserializer::from_str(raw.get());
    let staged = serde::de::DeserializeSeed::deserialize(RawTreeNodeSeed, &mut deserializer)?;
    deserializer.end()?;
    drop(deserializer);

    match staged.kind {
        TreeKind::Leaf => {
            let session = serde_json::from_str::<usize>(
                staged
                    .session
                    .required::<serde_json::Error>("session")?
                    .get(),
            )?;
            if tree_budget.leaves >= MAX_RESTORED_PANES_PER_TAB {
                budget.layout_failure = Some(RepairKind::LayoutPanes);
                return Err(<serde_json::Error as serde::de::Error>::custom(
                    format_args!("pane tree exceeds its {MAX_RESTORED_PANES_PER_TAB}-pane limit"),
                ));
            }
            tree_budget.leaves += 1;
            Ok(PaneTreeSnapshot::Leaf { session })
        }
        TreeKind::Split => {
            let axis = decode_axis(
                staged.axis.required::<serde_json::Error>("axis")?,
                budget,
                "pane tree axis",
            )?;
            let ratios = staged
                .ratios
                .optional::<serde_json::Error>("ratios")?
                .map(|raw| decode_ratios(raw, budget))
                .transpose()?
                .unwrap_or_default();
            let raw_children = decode_raw_children(
                staged.children.required::<serde_json::Error>("children")?,
                budget,
            )?;
            if !(2..=MAX_RESTORED_PANES_PER_TAB).contains(&raw_children.len()) {
                return Err(<serde_json::Error as serde::de::Error>::custom(
                    format_args!(
                        "pane split must contain 2..={MAX_RESTORED_PANES_PER_TAB} children"
                    ),
                ));
            }
            let mut children = Vec::with_capacity(raw_children.len());
            for child in raw_children {
                children.push(decode_tree_node(child, budget, tree_budget, depth + 1)?);
            }
            Ok(PaneTreeSnapshot::Split {
                axis,
                ratios,
                children,
            })
        }
    }
}

fn decode_tree(
    raw: &serde_json::value::RawValue,
    budget: &mut DecodeBudget,
) -> Result<PaneTreeSnapshot, serde_json::Error> {
    decode_tree_node(raw, budget, &mut TreeBudget::new(), 0)
}

/// Optional title validation mirrors `sanitize`: invalid text becomes `None`
/// and does not invalidate an otherwise usable tab.
struct TitleSeed<'a> {
    budget: &'a mut DecodeBudget,
}

impl<'de> serde::de::DeserializeSeed<'de> for TitleSeed<'_> {
    type Value = Option<String>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_option(self)
    }
}

impl<'de> serde::de::Visitor<'de> for TitleSeed<'_> {
    type Value = Option<String>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("null or a bounded tab title")
    }

    fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_some<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_str(TitleValueVisitor {
            budget: self.budget,
        })
    }
}

struct TitleValueVisitor<'a> {
    budget: &'a mut DecodeBudget,
}

impl serde::de::Visitor<'_> for TitleValueVisitor<'_> {
    type Value = Option<String>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "a tab title of at most {MAX_RESTORED_TAB_TITLE_BYTES} bytes"
        )
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        if restored_tab_title_raw_is_invalid(value) {
            self.budget.report.add(RepairKind::InvalidTitle, 1);
            return Ok(None);
        }
        let bounded = bound_tab_title_draft(value);
        if restored_tab_title_is_invalid(&bounded) {
            self.budget.report.add(RepairKind::InvalidTitle, 1);
            return Ok(None);
        }
        self.budget.charge_text::<E>("tab title", bounded.len())?;
        Ok(Some(bounded))
    }

    fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
        self.visit_str(&value)
    }
}

struct RawTab<'de> {
    tree: &'de serde_json::value::RawValue,
    focus: Option<usize>,
    title: Option<String>,
    pinned: bool,
    marked: bool,
    private_title: bool,
    presentation: Option<crate::config::TerminalMode>,
}

struct RawTabSeed<'a> {
    budget: &'a mut DecodeBudget,
}

impl<'de> serde::de::DeserializeSeed<'de> for RawTabSeed<'_> {
    type Value = RawTab<'de>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> serde::de::Visitor<'de> for RawTabSeed<'_> {
    type Value = RawTab<'de>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a bounded tab snapshot")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        use serde::de::Error as _;

        let mut tree = DeferredRawField::default();
        let mut focus: Option<Option<usize>> = None;
        let mut title: Option<Option<String>> = None;
        let mut pinned = None;
        let mut marked = None;
        let mut private_title = None;
        let mut presentation = None;
        while let Some(key) = map.next_key::<SnapshotField>()? {
            match key {
                SnapshotField::Tree => tree.read(&mut map)?,
                SnapshotField::Focus => {
                    if focus.is_some() {
                        return Err(A::Error::duplicate_field("focus"));
                    }
                    focus = Some(map.next_value::<Option<usize>>()?);
                }
                SnapshotField::Title => {
                    if title.is_some() {
                        return Err(A::Error::duplicate_field("title"));
                    }
                    title = Some(map.next_value_seed(TitleSeed {
                        budget: self.budget,
                    })?);
                }
                SnapshotField::Pinned => {
                    if pinned.is_some() {
                        return Err(A::Error::duplicate_field("pinned"));
                    }
                    pinned = Some(map.next_value::<bool>()?);
                }
                SnapshotField::Marked => {
                    if marked.is_some() {
                        return Err(A::Error::duplicate_field("marked"));
                    }
                    marked = Some(map.next_value::<bool>()?);
                }
                SnapshotField::Presentation => {
                    if presentation.is_some() {
                        return Err(A::Error::duplicate_field("presentation"));
                    }
                    // A newer client may write a mode this one cannot render.
                    // Keep the tree and focus without retaining arbitrary text.
                    let raw = map.next_value::<&serde_json::value::RawValue>()?;
                    use crate::config::TerminalMode;
                    presentation = Some(if raw.get().len() <= 64 {
                        match serde_json::from_str::<TerminalMode>(raw.get()) {
                            Ok(TerminalMode::Normal) => Some(TerminalMode::Block),
                            result => result.ok(),
                        }
                    } else {
                        None
                    });
                }
                SnapshotField::PrivateTitle => {
                    if private_title.is_some() {
                        return Err(A::Error::duplicate_field("private_title"));
                    }
                    private_title = Some(map.next_value::<bool>()?);
                }
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        Ok(RawTab {
            tree: tree.required::<A::Error>("tree")?,
            focus: focus.unwrap_or(None),
            title: title.unwrap_or(None),
            pinned: pinned.unwrap_or(false),
            marked: marked.unwrap_or(false),
            private_title: private_title.unwrap_or(false),
            presentation: presentation.flatten(),
        })
    }
}

struct RawTabs<'de> {
    tabs: Vec<&'de serde_json::value::RawValue>,
    truncated: usize,
}

struct RawTabsSeed;

impl<'de> serde::de::DeserializeSeed<'de> for RawTabsSeed {
    type Value = RawTabs<'de>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> serde::de::Visitor<'de> for RawTabsSeed {
    type Value = RawTabs<'de>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "at most {MAX_RESTORED_TABS} tab snapshots")
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut tabs = Vec::with_capacity(
            seq.size_hint()
                .unwrap_or(MAX_RESTORED_TABS)
                .min(MAX_RESTORED_TABS),
        );
        let mut input_count = 0;
        while input_count < MAX_RESTORED_TABS {
            let Some(raw) = seq.next_element::<&'de serde_json::value::RawValue>()? else {
                return Ok(RawTabs { tabs, truncated: 0 });
            };
            input_count += 1;
            tabs.push(raw);
        }
        let mut truncated = 0usize;
        while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
            truncated = truncated.saturating_add(1);
        }
        Ok(RawTabs { tabs, truncated })
    }
}

fn decode_tab(
    raw: &serde_json::value::RawValue,
    budget: &mut DecodeBudget,
) -> Result<TabSnapshot, serde_json::Error> {
    let mut deserializer = serde_json::Deserializer::from_str(raw.get());
    let staged = serde::de::DeserializeSeed::deserialize(RawTabSeed { budget }, &mut deserializer)?;
    deserializer.end()?;
    drop(deserializer);
    let tree = decode_tree(staged.tree, budget)?;
    Ok(TabSnapshot {
        tree,
        focus: staged.focus,
        title: staged.title,
        pinned: staged.pinned,
        marked: staged.marked,
        private_title: staged.private_title,
        presentation: staged.presentation,
    })
}

struct DecodedTabs {
    tabs: Vec<TabSnapshot>,
    retained_input_indices: Vec<usize>,
}

fn decode_tabs(
    raw: &serde_json::value::RawValue,
    budget: &mut DecodeBudget,
) -> Result<DecodedTabs, serde_json::Error> {
    let mut deserializer = serde_json::Deserializer::from_str(raw.get());
    let staged = serde::de::DeserializeSeed::deserialize(RawTabsSeed, &mut deserializer)?;
    deserializer.end()?;
    drop(deserializer);
    budget.report.add(RepairKind::ExtraTabs, staged.truncated);
    let mut tabs = Vec::with_capacity(staged.tabs.len());
    let mut retained_input_indices = Vec::with_capacity(staged.tabs.len());
    for (input_index, raw_tab) in staged.tabs.into_iter().enumerate() {
        let before = *budget;
        match decode_tab(raw_tab, budget) {
            Ok(tab) => {
                tabs.push(tab);
                retained_input_indices.push(input_index);
            }
            Err(_) => {
                budget.discard(before, RepairKind::InvalidTab);
            }
        }
    }
    Ok(DecodedTabs {
        tabs,
        retained_input_indices,
    })
}

fn remap_active_tab(active: Option<usize>, tabs: &DecodedTabs) -> (Option<usize>, bool) {
    let Some(active) = active else {
        return (None, false);
    };
    if tabs.tabs.is_empty() {
        return (None, true);
    }
    let retained = tabs
        .retained_input_indices
        .iter()
        .position(|index| *index == active);
    if let Some(retained) = retained {
        return (Some(retained), false);
    }
    let fallback = tabs
        .retained_input_indices
        .iter()
        .position(|index| *index > active)
        .or_else(|| tabs.tabs.len().checked_sub(1));
    (fallback, true)
}

fn decode_sessions(
    raw: &serde_json::value::RawValue,
    budget: &mut DecodeBudget,
) -> Result<Vec<SessionSnapshot>, serde_json::Error> {
    let mut deserializer = serde_json::Deserializer::from_str(raw.get());
    let sessions =
        serde::de::DeserializeSeed::deserialize(SessionsSeed { budget }, &mut deserializer)?;
    deserializer.end()?;
    drop(deserializer);
    Ok(sessions)
}

fn decode_split(
    raw: &serde_json::value::RawValue,
    budget: &mut DecodeBudget,
) -> Result<SplitSnapshot, serde_json::Error> {
    let mut deserializer = serde_json::Deserializer::from_str(raw.get());
    let split = serde::de::DeserializeSeed::deserialize(SplitSeed { budget }, &mut deserializer)?;
    deserializer.end()?;
    drop(deserializer);
    Ok(split)
}

fn raw_is_null(raw: &serde_json::value::RawValue) -> bool {
    raw.get().trim() == "null"
}

fn decode_bounded_snapshot_with_text_budget(
    content: &str,
    text_budget: usize,
) -> Result<(SessionsSnapshot, RecoveryReport), serde_json::Error> {
    let mut deserializer = serde_json::Deserializer::from_str(content);
    let raw = serde::de::DeserializeSeed::deserialize(RawSessionsSeed, &mut deserializer)?;
    deserializer.end()?;
    drop(deserializer);

    // Validate the envelope before decoding any owned session or layout data,
    // regardless of where `version` appeared in the JSON object.
    if !(1..=2).contains(&raw.version) {
        return Err(<serde_json::Error as serde::de::Error>::custom(
            format_args!("unsupported session snapshot version {}", raw.version),
        ));
    }

    let mut budget = DecodeBudget::new(text_budget);
    let sessions = decode_sessions(raw.sessions, &mut budget)?;
    let decoded_tabs = match raw.tabs {
        Some(raw_tabs) => {
            let before = budget;
            match decode_tabs(raw_tabs, &mut budget) {
                Ok(tabs) => tabs,
                Err(_) => {
                    budget.discard(before, RepairKind::InvalidTabsContainer);
                    DecodedTabs {
                        tabs: Vec::new(),
                        retained_input_indices: Vec::new(),
                    }
                }
            }
        }
        None => DecodedTabs {
            tabs: Vec::new(),
            retained_input_indices: Vec::new(),
        },
    };
    let (active_tab, active_tab_repaired) = remap_active_tab(raw.active_tab, &decoded_tabs);
    budget
        .report
        .add(RepairKind::ActiveTab, usize::from(active_tab_repaired));

    let tree = match raw.tree.filter(|raw_tree| !raw_is_null(raw_tree)) {
        Some(raw_tree) => {
            let before = budget;
            match decode_tree(raw_tree, &mut budget) {
                Ok(tree) => Some(tree),
                Err(_) => {
                    budget.discard(before, RepairKind::LegacyTree);
                    None
                }
            }
        }
        None => None,
    };

    let split = match raw.split.filter(|raw_split| !raw_is_null(raw_split)) {
        Some(raw_split) => {
            let before = budget;
            match decode_split(raw_split, &mut budget) {
                Ok(split) => Some(split),
                Err(_) => {
                    budget.discard(before, RepairKind::LegacySplit);
                    None
                }
            }
        }
        None => None,
    };

    let warnings = budget.report;
    Ok((
        SessionsSnapshot {
            version: raw.version,
            sessions,
            active_index: raw.active_index,
            split,
            tree,
            tabs: decoded_tabs.tabs,
            active_tab,
        },
        warnings,
    ))
}

fn decode_bounded_snapshot(
    content: &str,
) -> Result<(SessionsSnapshot, RecoveryReport), serde_json::Error> {
    decode_bounded_snapshot_with_text_budget(content, MAX_RESTORED_TEXT_BYTES)
}

impl SessionsSnapshot {
    pub fn new(
        sessions: Vec<SessionSnapshot>,
        active_index: Option<usize>,
        tabs: Vec<TabSnapshot>,
        active_tab: Option<usize>,
    ) -> Self {
        // 兼容字段：给旧版本当前标签页的树，而不是一个空布局。
        let tree = active_tab
            .and_then(|idx| tabs.get(idx))
            .or_else(|| tabs.first())
            .map(|tab| tab.tree.clone());
        SessionsSnapshot {
            version: 2,
            sessions,
            active_index,
            split: None,
            tree,
            tabs,
            active_tab,
        }
    }

    /// 从文件加载。文件不存在与文件读不动是两种结果，见 [`SnapshotLoad`]。
    pub fn load(path: &Path) -> SnapshotLoad {
        // Let the no-follow reader distinguish a missing entry from an
        // unreadable one. Path::exists follows symlinks and hides I/O errors,
        // bypassing quarantine for dangling links and symlink loops.
        let content = match crate::persistence::read_text_bounded(path, MAX_SNAPSHOT_BYTES) {
            Ok(content) => content,
            // A genuinely absent entry (including one just removed by another
            // process) has nothing to quarantine.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return SnapshotLoad::Missing
            }
            Err(error) => return SnapshotLoad::Unreadable(error.to_string()),
        };
        match decode_bounded_snapshot(&content) {
            Ok((mut snapshot, mut warnings)) => {
                warnings.merge(snapshot.sanitize());
                for warning in warnings.messages() {
                    log::warn!("[SessionPersistence] {warning}");
                }
                SnapshotLoad::Loaded {
                    snapshot: Box::new(snapshot),
                    report: warnings,
                    original: Some(content),
                }
            }
            Err(error) => SnapshotLoad::Unreadable(error.to_string()),
        }
    }

    /// Sanitize this transient layout in place so completed-history ownership
    /// is bound to exactly the pane IDs that are written to disk.
    pub fn encode(&mut self) -> Result<EncodedSnapshot, Box<dyn std::error::Error>> {
        let warnings = self.sanitize();
        let json = serde_json::to_string_pretty(self)?;
        if json.len() as u64 > MAX_SNAPSHOT_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::FileTooLarge,
                format!(
                    "bounded session snapshot is {} bytes; limit is {MAX_SNAPSHOT_BYTES}",
                    json.len()
                ),
            )
            .into());
        }
        Ok(EncodedSnapshot { json, warnings })
    }

    /// Reconcile persisted indices with the shells that actually spawned.
    /// Both saved-cwd and default-cwd attempts can fail, so compacting the
    /// runtime session vector must also compact every saved pane reference.
    pub fn retain_restored_sessions(&mut self, keep: &[bool]) {
        let mut next = 0;
        let remap: Vec<Option<usize>> = (0..self.sessions.len())
            .map(|old| {
                keep.get(old).copied().unwrap_or(false).then(|| {
                    let new = next;
                    next += 1;
                    new
                })
            })
            .collect();
        let active_tab_survives = self
            .active_tab
            .and_then(|index| self.tabs.get(index))
            .is_some_and(|tab| prune_tree(&tab.tree, &remap).is_some());
        let pruned = prune_sessions(
            std::mem::take(&mut self.sessions),
            std::mem::take(&mut self.tabs),
            self.active_index,
            self.active_tab,
            keep,
        );
        self.sessions = pruned.sessions;
        self.tabs = pruned.tabs;
        self.active_index = pruned.active_index;
        // Without a surviving selected tab, the controller must follow the
        // surviving active session rather than an unrelated compacted index.
        self.active_tab = active_tab_survives.then_some(pruned.active_tab).flatten();
        self.tree = self.tree.as_ref().and_then(|tree| prune_tree(tree, &remap));
        self.split = self.split.take().and_then(|split| {
            let focused_session = split.panes.get(split.focused).copied();
            let aligned = split.ratios.len() == split.panes.len();
            let mut panes = Vec::new();
            let mut ratios = Vec::new();
            let mut focused = 0;
            for (index, old) in split.panes.into_iter().enumerate() {
                if let Some(new) = remap.get(old).copied().flatten() {
                    if focused_session == Some(old) {
                        focused = panes.len();
                    }
                    panes.push(new);
                    ratios.push(if aligned { split.ratios[index] } else { 1.0 });
                }
            }
            (panes.len() >= 2).then_some(SplitSnapshot {
                mode: split.mode,
                ratios,
                panes,
                focused,
            })
        });
    }

    fn sanitize(&mut self) -> RecoveryReport {
        let mut warnings = RecoveryReport::default();
        if self.sessions.len() > MAX_RESTORED_SESSIONS {
            warnings.add(
                RepairKind::ExtraSessions,
                self.sessions.len() - MAX_RESTORED_SESSIONS,
            );
            self.sessions.truncate(MAX_RESTORED_SESSIONS);
        }
        let mut seen_history_ids = std::collections::HashSet::new();
        let duplicate_history_ids: std::collections::HashSet<_> = self
            .sessions
            .iter()
            .filter_map(|session| session.pane_history_id)
            .filter(|&id| !seen_history_ids.insert(id))
            .collect();
        let mut invalid_cwds = 0usize;
        for session in &mut self.sessions {
            if session
                .pane_history_id
                .is_some_and(|id| id.is_nil() || duplicate_history_ids.contains(&id))
            {
                session.pane_history_id = None;
                warnings.add(RepairKind::InvalidPaneHistory, 1);
            }
            if session
                .cwd
                .as_ref()
                .is_some_and(|cwd| restored_cwd_is_unsafe(cwd))
            {
                session.cwd = None;
                invalid_cwds += 1;
            }
        }
        if invalid_cwds > 0 {
            warnings.add(RepairKind::InvalidCwd, invalid_cwds);
        }
        if self
            .active_index
            .is_some_and(|index| index >= self.sessions.len())
        {
            self.active_index = self.sessions.len().checked_sub(1);
            warnings.add(RepairKind::ActiveSession, 1);
        }

        warnings.add(
            RepairKind::ExtraTabs,
            self.tabs.len().saturating_sub(MAX_RESTORED_TABS),
        );
        self.tabs.truncate(MAX_RESTORED_TABS);
        self.tabs
            .retain_mut(|tab| match sanitize_tree_shape(&mut tab.tree) {
                Ok(adjusted) => {
                    warnings.add(RepairKind::LayoutAdjusted, usize::from(adjusted));
                    true
                }
                Err(reason) => {
                    warnings.add(reason, 1);
                    false
                }
            });
        // 标题是自由文本，会原样出现在标签栏上：控制字符和超长串在这里就
        // 丢弃，而不是等到渲染时才发现。视觉欺骗字符与实时路径一样替换为
        // U+FFFD；替换后为空的标题按无效处理。
        let mut invalid_titles = 0usize;
        for tab in &mut self.tabs {
            if tab.title.as_ref().is_some_and(|title| {
                restored_tab_title_raw_is_invalid(title)
                    || restored_tab_title_is_invalid(&bound_tab_title_draft(title.as_str()))
            }) {
                tab.title = None;
                invalid_titles += 1;
            } else if let Some(title) = tab.title.as_mut() {
                *title = bound_tab_title_draft(title.as_str());
            }
        }
        if invalid_titles > 0 {
            warnings.add(RepairKind::InvalidTitle, invalid_titles);
        }
        if let Some(tree) = self.tree.as_mut() {
            match sanitize_tree_shape(tree) {
                Ok(adjusted) => warnings.add(RepairKind::LayoutAdjusted, usize::from(adjusted)),
                Err(reason) => {
                    self.tree = None;
                    warnings.add(
                        if reason == RepairKind::InvalidTab {
                            RepairKind::LegacyTree
                        } else {
                            reason
                        },
                        1,
                    );
                }
            }
        }
        if self.split.as_mut().is_some_and(|split| {
            if !matches!(split.mode.as_str(), "vertical" | "horizontal")
                || !(2..=MAX_RESTORED_PANES_PER_TAB).contains(&split.panes.len())
            {
                return true;
            }
            if ratios_need_repair(split.panes.len(), &split.ratios)
                || split.focused >= split.panes.len()
            {
                warnings.add(RepairKind::LayoutAdjusted, 1);
            }
            split.ratios.truncate(split.panes.len());
            split.focused = split.focused.min(split.panes.len().saturating_sub(1));
            false
        }) {
            self.split = None;
            warnings.add(RepairKind::LegacySplit, 1);
        }
        if self
            .active_tab
            .is_some_and(|index| index >= self.tabs.len())
        {
            self.active_tab = self.tabs.len().checked_sub(1);
            warnings.add(RepairKind::ActiveTab, 1);
        }
        warnings
    }
}

/// Apply the restart budget *before* remapping pane trees. Truncating the
/// session and tab vectors independently drops the wrong tabs after a reorder
/// and can leave even the active split pointing past the end of `sessions`.
/// Preserve eligible panes in the current tab, filling the remaining slots in
/// session order. Never re-enable a session excluded by the caller.
pub fn limit_saved_sessions(keep: &mut [bool], active_panes: &[usize]) -> usize {
    let omitted = keep
        .iter()
        .filter(|&&eligible| eligible)
        .count()
        .saturating_sub(MAX_RESTORED_SESSIONS);
    // A live tab has at most 12 panes. Bound the preference list as well so
    // even an oversized input cannot prevent us from enforcing the limit.
    let preferred = &active_panes[..active_panes.len().min(MAX_RESTORED_SESSIONS)];
    for (_, eligible) in keep
        .iter_mut()
        .enumerate()
        .rev()
        .filter(|(index, eligible)| **eligible && !preferred.contains(index))
        .take(omitted)
    {
        *eligible = false;
    }
    omitted
}

/// 按索引剔除会话后的快照重映射结果。
///
/// 任务终端（Agent / 校验）只存在于运行时：它们的任务元数据不进快照，重启后
/// 只会变成一个恰好落在任务 worktree 里的普通 shell，极易误操作。所以保存端
/// 把它们整个从快照里剔除，而不是恢复原样。剔除会移动其余会话的下标，因此
/// 所有引用会话索引的地方——窗格树叶子、标签页焦点、活动索引——都必须经这张
/// 重映射表改写；失去全部窗格的标签页随之移除。
pub struct PrunedSessions {
    pub sessions: Vec<SessionSnapshot>,
    pub tabs: Vec<TabSnapshot>,
    pub active_index: Option<usize>,
    pub active_tab: Option<usize>,
}

/// 从快照中剔除 `keep` 为 `false` 的会话（按下标），并重映射所有指向会话索引
/// 的引用。`keep` 短于 `sessions` 时按剔除处理（宁缺毋滥）。只剩一个幸存子节点
/// 的 Split 塌缩为该子节点；全部子节点被剔除的标签页整体移除。活动会话/标签页
/// 被剔除时优先跟随幸存标签页的焦点，否则回退到第一个幸存者。
pub fn prune_sessions(
    sessions: Vec<SessionSnapshot>,
    tabs: Vec<TabSnapshot>,
    active_index: Option<usize>,
    active_tab: Option<usize>,
    keep: &[bool],
) -> PrunedSessions {
    // 旧下标 -> 新下标；被剔除的会话为 None。
    let mut remap: Vec<Option<usize>> = vec![None; sessions.len()];
    let mut kept_sessions = Vec::new();
    for (old, snap) in sessions.into_iter().enumerate() {
        if keep.get(old).copied().unwrap_or(false) {
            remap[old] = Some(kept_sessions.len());
            kept_sessions.push(snap);
        }
    }

    let mut kept_tabs = Vec::new();
    let mut tab_remap: Vec<Option<usize>> = vec![None; tabs.len()];
    for (old_tab, tab) in tabs.into_iter().enumerate() {
        let Some(tree) = prune_tree(&tab.tree, &remap) else {
            continue;
        };
        // 焦点会话被剔除时退到幸存树的第一个叶子；恢复端只要求焦点指向本页
        // 仍拥有的窗格。
        let focus = tab
            .focus
            .and_then(|session| remap.get(session).copied().flatten())
            .or_else(|| first_leaf(&tree));
        tab_remap[old_tab] = Some(kept_tabs.len());
        kept_tabs.push(TabSnapshot {
            tree,
            focus,
            title: tab.title,
            pinned: tab.pinned,
            marked: tab.marked,
            private_title: tab.private_title,
            presentation: tab.presentation,
        });
    }

    let active_tab = active_tab
        .and_then(|index| tab_remap.get(index).copied().flatten())
        .or((!kept_tabs.is_empty()).then_some(0));
    let active_index = active_index
        .and_then(|index| remap.get(index).copied().flatten())
        .or_else(|| active_tab.and_then(|index| kept_tabs[index].focus))
        .or((!kept_sessions.is_empty()).then_some(0));
    PrunedSessions {
        sessions: kept_sessions,
        tabs: kept_tabs,
        active_index,
        active_tab,
    }
}

/// 重映射一棵窗格树，剔除指向被删会话的叶子。Split 只剩一个幸存子节点时
/// 塌缩掉这一层，免得恢复端见到单子节点 Split 直接拒掉整棵树。
fn prune_tree(tree: &PaneTreeSnapshot, remap: &[Option<usize>]) -> Option<PaneTreeSnapshot> {
    match tree {
        PaneTreeSnapshot::Leaf { session } => remap
            .get(*session)
            .copied()
            .flatten()
            .map(|session| PaneTreeSnapshot::Leaf { session }),
        PaneTreeSnapshot::Split {
            axis,
            ratios,
            children,
        } => {
            let ratios_aligned = ratios.len() == children.len();
            let mut kept: Vec<(PaneTreeSnapshot, f32)> = Vec::new();
            for (index, child) in children.iter().enumerate() {
                if let Some(child) = prune_tree(child, remap) {
                    // 占比只对齐保留；恢复端会重新归一化，剔除一个子节点后
                    // 总和不足 1 没有问题。
                    let ratio = if ratios_aligned { ratios[index] } else { 1.0 };
                    kept.push((child, ratio));
                }
            }
            match kept.len() {
                0 => None,
                1 => Some(kept.pop().expect("len checked").0),
                _ => Some(PaneTreeSnapshot::Split {
                    axis: axis.clone(),
                    ratios: kept.iter().map(|(_, ratio)| *ratio).collect(),
                    children: kept.into_iter().map(|(child, _)| child).collect(),
                }),
            }
        }
    }
}

/// 幸存窗格树的第一个叶子（会话索引），用于修复被剔除的焦点。
fn first_leaf(tree: &PaneTreeSnapshot) -> Option<usize> {
    match tree {
        PaneTreeSnapshot::Leaf { session } => Some(*session),
        PaneTreeSnapshot::Split { children, .. } => children.iter().find_map(first_leaf),
    }
}

/// Missing/empty ratios are a supported legacy default, not damage. Explicit
/// unusable ratios are replaced by equal shares in the existing core converter.
fn ratios_need_repair(panes: usize, ratios: &[f32]) -> bool {
    if ratios.is_empty() {
        return false;
    }
    let sum: f32 = ratios.iter().sum();
    ratios.len() != panes
        || ratios
            .iter()
            .any(|ratio| !ratio.is_finite() || *ratio <= 0.0)
        || !sum.is_finite()
        || sum <= f32::EPSILON
}

fn sanitize_tree_shape(tree: &mut PaneTreeSnapshot) -> Result<bool, RepairKind> {
    fn visit(
        tree: &mut PaneTreeSnapshot,
        depth: usize,
        nodes: &mut usize,
        leaves: &mut usize,
    ) -> Result<bool, RepairKind> {
        if depth > MAX_RESTORED_LAYOUT_DEPTH {
            return Err(RepairKind::LayoutDepth);
        }
        if *nodes >= MAX_RESTORED_LAYOUT_NODES {
            return Err(RepairKind::LayoutNodes);
        }
        *nodes += 1;
        let mut adjusted = false;
        match tree {
            PaneTreeSnapshot::Leaf { .. } => {
                *leaves += 1;
                if *leaves > MAX_RESTORED_PANES_PER_TAB {
                    return Err(RepairKind::LayoutPanes);
                }
            }
            PaneTreeSnapshot::Split {
                axis,
                ratios,
                children,
            } => {
                if !matches!(axis.as_str(), "vertical" | "horizontal") || children.len() < 2 {
                    return Err(RepairKind::InvalidTab);
                }
                if children.len() > MAX_RESTORED_PANES_PER_TAB {
                    return Err(RepairKind::LayoutPanes);
                }
                adjusted |= ratios_need_repair(children.len(), ratios);
                ratios.truncate(children.len());
                for child in children {
                    adjusted |= visit(child, depth + 1, nodes, leaves)?;
                }
            }
        }
        Ok(adjusted)
    }
    visit(tree, 0, &mut 0, &mut 0)
}

/// 尝试获取单实例锁。成功返回持锁守卫（需在进程生命周期内持有），
/// 失败（已有实例运行）返回 `None`。端口自 ember `try_acquire_instance_lock`。
pub fn try_acquire_instance_lock() -> Option<InstanceLock> {
    let lock_path = dirs::config_dir()?.join("frost").join("instance.lock");
    let file = try_acquire_instance_lock_at(&lock_path)?;
    InstanceLock::register(file)
        .inspect_err(|error| log::warn!("[SessionPersistence] {error}"))
        .ok()
}

fn try_acquire_instance_lock_at(lock_path: &Path) -> Option<std::fs::File> {
    use std::io::{Seek, Write};

    // The old create(true) open followed a pre-positioned instance.lock
    // symlink and later truncated its target. The shared hardened opener uses
    // O_NOFOLLOW, 0600, owner/nlink validation and CLOEXEC before flocking.
    //
    // PTY children explicitly close the registered inherited descriptor
    // immediately after fork, so application-spawned children cannot extend
    // the lock lifetime. Retain a small bounded retry for the transient
    // fork→exec window where an inherited flock is still visible.
    let retry_deadline = std::time::Instant::now() + INSTANCE_LOCK_RETRY_WINDOW;
    let mut file = loop {
        match crate::persistence::try_acquire_process_lock(lock_path) {
            Ok(Some(file)) => break file,
            Ok(None) => {
                let now = std::time::Instant::now();
                if now >= retry_deadline {
                    return None;
                }
                std::thread::sleep(
                    INSTANCE_LOCK_RETRY_INTERVAL.min(retry_deadline.saturating_duration_since(now)),
                );
            }
            Err(error) => {
                log::warn!("Cannot acquire instance lock: {error}");
                return None;
            }
        }
    };
    // Truncate only after owning the lock. A losing second instance must not
    // erase the first instance's diagnostic PID.
    if let Err(error) = file
        .set_len(0)
        .and_then(|_| file.seek(std::io::SeekFrom::Start(0)).map(|_| ()))
        .and_then(|_| write!(file, "{}", std::process::id()))
        .and_then(|_| file.sync_data())
    {
        log::warn!(
            "Cannot initialize instance lock {}: {error}",
            lock_path.display()
        );
        return None;
    }
    Some(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_private(path: &std::path::Path, contents: impl AsRef<[u8]>) {
        std::fs::write(path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    fn scratch(label: &str) -> std::path::PathBuf {
        let root =
            std::env::temp_dir().join(format!("frost-snapshot-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        root
    }

    fn decode_and_sanitize(contents: &str) -> (SessionsSnapshot, Vec<String>) {
        let (mut snapshot, mut warnings) = decode_bounded_snapshot(contents).unwrap();
        warnings.merge(snapshot.sanitize());
        (snapshot, warnings.messages())
    }

    fn decoded_report(contents: &str) -> (SessionsSnapshot, RecoveryReport) {
        let (mut snapshot, mut report) = decode_bounded_snapshot(contents).unwrap();
        report.merge(snapshot.sanitize());
        (snapshot, report)
    }

    #[test]
    fn saved_presentation_round_trips_with_the_tab_and_ignores_unknown_modes() {
        use crate::config::TerminalMode::{Block, Chat, Shell, Unified};
        let legacy = r#"{"version":2,"sessions":[{"cwd":"/tmp"}],"tabs":[{"tree":{"kind":"leaf","session":0},"pinned":true}]}"#;
        let (original, _) = decode_bounded_snapshot(legacy).unwrap();
        assert_eq!(original.tabs[0].presentation, None);
        for (wire, expected) in [
            ("shell", Some(Shell)),
            ("vte", Some(Shell)),
            ("block", Some(Block)),
            ("normal", Some(Block)),
            ("unified", Some(Unified)),
            ("chat", Some(Chat)),
            ("future", None),
            (&"x".repeat(1024), None),
        ] {
            let raw = legacy.replace(
                r#""pinned":true"#,
                &format!(r#""pinned":true,"presentation":"{wire}""#),
            );
            let (saved, _) = decode_bounded_snapshot(&raw).unwrap();
            assert!(saved.tabs[0].pinned);
            assert_eq!(saved.tabs[0].presentation, expected);
            let (again, _) =
                decode_bounded_snapshot(&serde_json::to_string(&saved).unwrap()).unwrap();
            assert_eq!(again.tabs[0].presentation, expected);
        }
    }

    #[test]
    fn pane_history_ids_leave_legacy_layouts_readable_and_refuse_ambiguous_ownership() {
        let unique = uuid::Uuid::new_v4();
        let duplicate = uuid::Uuid::new_v4();
        let contents = serde_json::json!({
            "version": 2,
            "sessions": [
                {"cwd": "/legacy"},
                {"cwd": "/first", "pane_history_id": duplicate},
                {"cwd": "/second", "pane_history_id": duplicate},
                {"cwd": "/third", "pane_history_id": unique},
                {"cwd": "/fourth", "pane_history_id": "invalid"},
            ],
        });
        let (mut snapshot, report) = decoded_report(&contents.to_string());
        assert_eq!(report.count(RepairKind::InvalidPaneHistory), 3);
        assert_eq!(snapshot.sessions.len(), 5);
        assert_eq!(snapshot.sessions[0].cwd.as_deref(), Some("/legacy"));
        assert_eq!(
            snapshot
                .sessions
                .iter()
                .map(|session| session.pane_history_id)
                .collect::<Vec<_>>(),
            vec![None, None, None, Some(unique), None]
        );
        let encoded = snapshot.encode().unwrap();
        let (restored, report) = decoded_report(encoded.json());
        assert_eq!(restored.sessions[3].pane_history_id, Some(unique));
        assert_eq!(report.count(RepairKind::InvalidPaneHistory), 0);
    }

    #[test]
    fn recovery_report_counts_retained_repairs_and_whole_discards_once() {
        let json = r#"{"version":2,"sessions":[{"cwd":"bad\u0000cwd"}],"tabs":[
            {"tree":{"kind":"leaf","session":0},"title":"bad\u202ename"},
            {"tree":{"kind":"split","axis":"bad","children":[]},"title":"bad\u0000name"},
            {"tree":{"kind":"leaf","session":0},"title":"good"}
        ]}"#;
        let (mut snapshot, report) = decoded_report(json);
        assert_eq!(snapshot.tabs.len(), 2);
        assert_eq!(report.count(RepairKind::InvalidCwd), 1);
        assert_eq!(report.count(RepairKind::InvalidTitle), 1);
        assert_eq!(report.count(RepairKind::InvalidTab), 1);
        assert!(!report.summary().contains("bad"));
        assert_eq!(snapshot.tabs[1].title.as_deref(), Some("good"));
        assert!(
            snapshot.sanitize().is_empty(),
            "already-applied repairs must not repeat"
        );
    }

    #[test]
    fn recovery_report_counts_extra_objects_without_inspecting_their_defects() {
        let sessions = std::iter::repeat_n(r#"{"cwd":null}"#, 35)
            .collect::<Vec<_>>()
            .join(",");
        let tabs = std::iter::repeat_n(r#"{"tree":{"kind":"leaf","session":0}}"#, 36)
            .collect::<Vec<_>>()
            .join(",");
        let (snapshot, report) = decoded_report(&format!(
            r#"{{"version":2,"sessions":[{sessions}],"tabs":[{tabs}]}}"#
        ));
        assert_eq!(snapshot.sessions.len(), 32);
        assert_eq!(snapshot.tabs.len(), 32);
        assert_eq!(report.count(RepairKind::ExtraSessions), 3);
        assert_eq!(report.count(RepairKind::ExtraTabs), 4);
        assert_eq!(report.count(RepairKind::InvalidTab), 0);
        let (_, malformed) = decoded_report(r#"{"version":2,"sessions":[],"tabs":{}}"#);
        assert_eq!(malformed.count(RepairKind::InvalidTabsContainer), 1);
        assert_eq!(malformed.count(RepairKind::InvalidTab), 0);
    }

    #[test]
    fn loaded_deep_tree_summary_uses_first_observed_node_limit_exactly() {
        let leaf = r#"{"kind":"leaf","session":0}"#;
        let mut deep = leaf.to_string();
        for _ in 0..65 {
            deep = format!(r#"{{"kind":"split","axis":"vertical","children":[{deep},{leaf}]}}"#);
        }
        let contents = format!(
            r#"{{"version":2,"sessions":[{{"cwd":null}}],"active_index":0,"tabs":[{{"tree":{leaf},"focus":0}},{{"tree":{deep}}}],"active_tab":0}}"#
        );
        let root = scratch("native-summary-1");
        let path = root.join("session_history.json");
        write_private(&path, &contents);
        let SnapshotLoad::Loaded {
            snapshot, report, ..
        } = SessionsSnapshot::load(&path)
        else {
            panic!("fixture must be a recoverable Loaded snapshot");
        };
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(snapshot.sessions.len(), 1);
        assert_eq!(snapshot.tabs.len(), 1);
        assert_eq!(report.count(RepairKind::LayoutNodes), 1);
        assert_eq!(report.count(RepairKind::LayoutDepth), 0);
        assert_eq!(report.summary(), "1 layouts discarded at the node limit");
    }

    #[test]
    fn loaded_35_sessions_summary_reports_three_skipped_and_32_retained_exactly() {
        let sessions = std::iter::repeat_n(r#"{"cwd":null}"#, 35)
            .collect::<Vec<_>>()
            .join(",");
        let tabs = (0..32)
            .map(|index| {
                format!(r#"{{"tree":{{"kind":"leaf","session":{index}}},"focus":{index}}}"#)
            })
            .collect::<Vec<_>>()
            .join(",");
        let contents = format!(
            r#"{{"version":2,"sessions":[{sessions}],"active_index":0,"tabs":[{tabs}],"active_tab":0}}"#
        );
        let root = scratch("native-summary-2");
        let path = root.join("session_history.json");
        write_private(&path, &contents);
        let SnapshotLoad::Loaded {
            snapshot, report, ..
        } = SessionsSnapshot::load(&path)
        else {
            panic!("fixture must be a recoverable Loaded snapshot");
        };
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(snapshot.sessions.len(), 32);
        assert_eq!(snapshot.tabs.len(), 32);
        assert_eq!(report.count(RepairKind::ExtraSessions), 3);
        assert_eq!(report.count(RepairKind::ExtraTabs), 0);
        assert_eq!(
            report.summary(),
            "3 extra sessions skipped (restored only the first 32)"
        );
    }

    #[test]
    fn recovery_resource_categories_are_observed_not_inferred_from_deep_input() {
        let leaf = r#"{"kind":"leaf","session":0}"#;
        let mut deep = leaf.to_string();
        for _ in 0..=MAX_RESTORED_LAYOUT_DEPTH {
            deep = format!(r#"{{"kind":"split","axis":"vertical","children":[{deep},{leaf}]}}"#);
        }
        let (_, report) = decoded_report(&format!(
            r#"{{"version":2,"sessions":[{{"cwd":null}}],"tabs":[{{"tree":{deep}}},{{"tree":{leaf}}}]}}"#
        ));
        assert_eq!(report.count(RepairKind::LayoutNodes), 1);
        assert_eq!(report.count(RepairKind::LayoutDepth), 0);
        assert_eq!(report.count(RepairKind::InvalidTab), 0);
        let raw = serde_json::value::RawValue::from_string(leaf.to_string()).unwrap();
        let mut budget = DecodeBudget::new(MAX_RESTORED_TEXT_BYTES);
        assert!(decode_tree_node(
            &raw,
            &mut budget,
            &mut TreeBudget::new(),
            MAX_RESTORED_LAYOUT_DEPTH + 1
        )
        .is_err());
        assert_eq!(budget.layout_failure, Some(RepairKind::LayoutDepth));
        let children = std::iter::repeat_n(leaf, 13).collect::<Vec<_>>().join(",");
        let (_, panes) = decoded_report(&format!(
            r#"{{"version":2,"sessions":[{{"cwd":null}}],"tabs":[{{"tree":{{"kind":"split","axis":"vertical","children":[{children}]}}}}]}}"#
        ));
        assert_eq!(panes.count(RepairKind::LayoutPanes), 1);
        assert_eq!(panes.count(RepairKind::InvalidTab), 0);
    }

    #[test]
    fn repaired_load_retains_exact_bytes_and_backup_never_moves_a_replaced_source() {
        let root = scratch("repair-exact-bytes");
        let path = root.join("session_history.json");
        let original = "{\n  \"version\": 2, \"sessions\": [], \"tabs\": {}\n}\n";
        write_private(&path, original);
        let SnapshotLoad::Loaded {
            snapshot,
            report,
            original: retained,
        } = SessionsSnapshot::load(&path)
        else {
            panic!("recoverable snapshot")
        };
        assert!(snapshot.sessions.is_empty());
        assert!(!report.is_empty());
        assert_eq!(retained.as_deref(), Some(original));
        // A later external replacement must not be renamed or used as the backup.
        write_private(&path, "new external bytes");
        assert_eq!(
            prepare_repaired_snapshot(&path, &report, retained.as_deref()),
            PreservationOutcome::Preserved
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"new external bytes");
        let backups = std::fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|entry| entry != &path)
            .collect::<Vec<_>>();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(&backups[0]).unwrap(), original.as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&backups[0]).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            prepare_repaired_snapshot(&path, &report, retained.as_deref()),
            PreservationOutcome::Preserved
        );
        assert!(
            !path.exists(),
            "preservation must never recreate the source"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn preservation_failure_blocks_without_chmod_or_overwriting_source() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("repair-unsafe-parent");
        let path = root.join("session_history.json");
        let original = r#"{"version":2,"sessions":[],"tabs":{}}"#;
        write_private(&path, original);
        let SnapshotLoad::Loaded {
            report,
            original: retained,
            ..
        } = SessionsSnapshot::load(&path)
        else {
            panic!("recoverable snapshot")
        };
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o777)).unwrap();
        let outcome = prepare_repaired_snapshot(&path, &report, retained.as_deref());
        assert_eq!(outcome, PreservationOutcome::Blocked);
        assert!(outcome.writes_blocked());
        assert_eq!(std::fs::read(&path).unwrap(), original.as_bytes());
        assert_eq!(
            std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o777
        );
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn clean_loaded_snapshot_has_no_report_or_backup() {
        let root = scratch("clean-no-report");
        let path = root.join("session_history.json");
        write_private(&path, r#"{"version":1,"sessions":[{"cwd":null}]}"#);
        let SnapshotLoad::Loaded {
            report, original, ..
        } = SessionsSnapshot::load(&path)
        else {
            panic!("clean snapshot")
        };
        assert!(report.is_empty());
        assert!(
            original.is_some(),
            "startup must still validate pane references"
        );
        assert_eq!(
            prepare_repaired_snapshot(&path, &report, None),
            PreservationOutcome::Unchanged
        );
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn layout_normalization_is_a_boolean_fact_and_preserves_the_source() {
        let root = scratch("layout-normalization");
        let path = root.join("session_history.json");
        let ratios = std::iter::repeat_n("1", 20).collect::<Vec<_>>().join(",");
        let original = format!(
            r#"{{"version":1,"sessions":[{{"cwd":null}}],"split":{{"mode":"vertical","panes":[0,0],"focused":9,"ratios":[{ratios}]}}}}"#
        );
        write_private(&path, &original);
        let SnapshotLoad::Loaded {
            mut snapshot,
            report,
            original: retained,
        } = SessionsSnapshot::load(&path)
        else {
            panic!("normalizable snapshot")
        };
        assert_eq!(report.count(RepairKind::LayoutAdjusted), 1);
        assert_eq!(snapshot.split.as_ref().unwrap().ratios.len(), 2);
        assert_eq!(snapshot.split.as_ref().unwrap().focused, 1);
        assert_eq!(retained.as_deref(), Some(original.as_str()));
        assert!(snapshot.sanitize().is_empty());
        assert_eq!(
            prepare_repaired_snapshot(&path, &report, retained.as_deref()),
            PreservationOutcome::Preserved
        );
        let source = r#"{"version":2,"sessions":[{"cwd":null}],"tabs":[{"tree":{"kind":"split","axis":"vertical","ratios":[1,2,3],"children":[{"kind":"leaf","session":0},{"kind":"leaf","session":0}]}}]}"#;
        let (_, report) = decoded_report(source);
        assert_eq!(report.count(RepairKind::LayoutAdjusted), 1);
        // The same speculative ratio repair in a discarded tab is rolled back.
        let source = format!(
            r#"{{"version":2,"sessions":[],"tabs":[{{"tree":{{"kind":"split","axis":"vertical","ratios":[{ratios}],"children":[]}}}}]}}"#
        );
        let (_, report) = decoded_report(&source);
        assert_eq!(report.count(RepairKind::LayoutAdjusted), 0);
        assert_eq!(report.count(RepairKind::InvalidTab), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn missing_bytes_or_symlink_parent_fail_closed_without_touching_source() {
        use std::os::unix::fs::symlink;
        let root = scratch("backup-symlink-parent");
        let safe = root.join("safe");
        std::fs::create_dir(&safe).unwrap();
        let path = safe.join("session_history.json");
        write_private(&path, "original bytes");
        let mut report = RecoveryReport::default();
        report.add(RepairKind::InvalidTab, 1);
        assert_eq!(
            prepare_repaired_snapshot(&path, &report, None),
            PreservationOutcome::Blocked
        );
        let link = root.join("link");
        symlink(&safe, &link).unwrap();
        assert_eq!(
            prepare_repaired_snapshot(
                &link.join("session_history.json"),
                &report,
                Some("original bytes")
            ),
            PreservationOutcome::Blocked
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"original bytes");
        assert_eq!(std::fs::read_dir(&safe).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn explicit_unusable_ratios_report_but_normal_weights_and_defaults_are_quiet() {
        for ratios in [
            vec![0.0, 1.0],
            vec![-1.0, 1.0],
            vec![1.0],
            vec![f32::MAX, f32::MAX],
            vec![1e-30, 1e-30],
        ] {
            assert!(ratios_need_repair(2, &ratios));
            assert_eq!(
                jterm_core::pane_layout::normalized_shares(2, &ratios),
                vec![0.5, 0.5]
            );
        }
        for ratios in [vec![], vec![1.0, 2.0], vec![0.25, 0.75]] {
            assert!(!ratios_need_repair(2, &ratios));
        }
        for raw in ["[0,1]", "[-1,1]", "[1]", "[1e-30,1e-30]"] {
            let (_, report) = decoded_report(&format!(
                r#"{{"version":1,"sessions":[{{"cwd":null}},{{"cwd":null}}],"split":{{"mode":"vertical","panes":[0,1],"focused":0,"ratios":{raw}}}}}"#
            ));
            assert_eq!(report.count(RepairKind::LayoutAdjusted), 1);
        }
    }

    #[cfg(unix)]
    #[test]
    fn unresolved_snapshot_symlinks_are_unreadable_and_preserved_for_quarantine() {
        use std::os::unix::fs::symlink;

        let root = scratch("unresolved-symlinks");
        for (name, target) in [
            ("dangling.json", "missing.json"),
            ("loop.json", "loop.json"),
        ] {
            let path = root.join(name);
            symlink(target, &path).unwrap();
            assert!(
                matches!(SessionsSnapshot::load(&path), SnapshotLoad::Unreadable(_)),
                "an existing unresolved symlink must not be mistaken for missing state"
            );
            assert_eq!(
                std::fs::read_link(&path).unwrap(),
                std::path::Path::new(target)
            );
            let backup = snapshot_file::quarantine_corrupt(&path).unwrap();
            assert_eq!(
                std::fs::read_link(&backup).unwrap(),
                std::path::Path::new(target)
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_missing_snapshot_is_not_reported_as_unreadable() {
        let root = scratch("missing");
        assert!(matches!(
            SessionsSnapshot::load(&root.join("session_history.json")),
            SnapshotLoad::Missing
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The distinction the restore path depends on: a corrupt snapshot must be
    /// `Unreadable`, not silently equivalent to "no snapshot", or the caller
    /// cannot know it has something to quarantine before the next autosave.
    #[test]
    fn a_corrupt_snapshot_is_unreadable_and_left_on_disk_for_quarantine() {
        let root = scratch("corrupt");
        let path = root.join("session_history.json");
        write_private(&path, b"{\"version\":2,\"sessions\":[{\"cwd\"");

        assert!(matches!(
            SessionsSnapshot::load(&path),
            SnapshotLoad::Unreadable(_)
        ));
        assert!(path.exists(), "load must not consume the evidence");

        let backup = snapshot_file::quarantine_corrupt(&path).unwrap();
        assert!(!path.exists());
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            b"{\"version\":2,\"sessions\":[{\"cwd\""
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_oversized_snapshot_is_rejected_rather_than_read() {
        let root = scratch("oversize");
        let path = root.join("session_history.json");
        // Valid JSON, so only the size bound can reject it.
        let padding = "x".repeat(MAX_SNAPSHOT_BYTES as usize);
        write_private(
            &path,
            format!("{{\"version\":2,\"sessions\":[],\"pad\":\"{padding}\"}}"),
        );

        assert!(matches!(
            SessionsSnapshot::load(&path),
            SnapshotLoad::Unreadable(_)
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    // The PTY launcher registers a single instance lock per process.
    #[cfg(unix)]
    static REGISTRATION: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(unix)]
    #[test]
    fn pending_save_does_not_block_on_a_busy_directory_or_lose_its_result() {
        use std::time::Duration;

        let _registration = REGISTRATION.lock().unwrap();
        let root = scratch("pending-save");
        let path = root.join("session_history.json");
        let file = try_acquire_instance_lock_at(&root.join("instance.lock")).unwrap();
        let owner = Arc::new(InstanceLock::register(file).unwrap());
        let mut snapshot =
            SessionsSnapshot::new(vec![SessionSnapshot::default()], Some(0), Vec::new(), None);
        let encoded = snapshot.encode().unwrap();
        let expected = encoded.json().to_owned();
        let directory = std::fs::File::open(&root).unwrap();
        directory.lock().unwrap();
        let pending =
            PendingSave::start(owner.clone(), path.clone(), snapshot, encoded, 0).unwrap();
        assert!(pending.poll(None).is_none());
        assert!(pending.poll(Some(Instant::now())).is_none());
        assert!(!path.exists());
        drop(directory);
        let deadline = Instant::now() + Duration::from_secs(5);
        assert_eq!(pending.poll(Some(deadline)).unwrap().unwrap(), expected);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);

        // A worker-side failure is reported, not mistaken for a clean save.
        let mut snapshot = pending.snapshot;
        let encoded = snapshot.encode().unwrap();
        let invalid = path.join("nested.json");
        let failed = PendingSave::start(owner, invalid, snapshot, encoded, 0).unwrap();
        assert!(failed.poll(Some(deadline)).unwrap().is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn save_round_trips_and_leaves_the_snapshot_private() {
        use std::os::unix::fs::PermissionsExt;

        let root = scratch("save");
        // A directory level that does not exist yet, so save has to create it.
        let path = root.join("state").join("session_history.json");
        let mut snapshot = SessionsSnapshot::new(
            vec![SessionSnapshot {
                cwd: Some("/tmp".to_string()),
                pane_history_id: Some(uuid::Uuid::nil()),
            }],
            Some(0),
            Vec::new(),
            None,
        );
        let encoded = snapshot.encode().unwrap();
        assert_eq!(snapshot.sessions[0].pane_history_id, None);
        assert_eq!(encoded.warnings.count(RepairKind::InvalidPaneHistory), 1);
        let expected = encoded.json().to_owned();
        let cached = encoded.save(&path).unwrap();
        assert_eq!(cached, expected);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), cached);

        let SnapshotLoad::Loaded { snapshot: back, .. } = SessionsSnapshot::load(&path) else {
            panic!("a snapshot this app just wrote must load");
        };
        assert_eq!(back.sessions.len(), 1);
        assert_eq!(back.sessions[0].cwd.as_deref(), Some("/tmp"));
        assert_eq!(back.sessions[0].pane_history_id, None);

        // The cwd of every pane is a map of the user's filesystem.
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        // The old fs::write + rename left a `session_history.json.tmp` behind on
        // any failure; nothing but the snapshot may remain.
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn instance_lock_is_private_exclusive_and_never_truncated_by_a_loser() {
        use std::os::unix::fs::PermissionsExt;

        let root = scratch("instance-lock");
        let path = root.join("instance.lock");
        let first = try_acquire_instance_lock_at(&path).expect("first owner acquires lock");
        let pid = std::process::id().to_string();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), pid);
        assert!(
            try_acquire_instance_lock_at(&path).is_none(),
            "second owner must not acquire or rewrite the held lock"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), pid);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        drop(first);
        // Other tests exercise the real fork→exec PTY boundary in parallel.
        // A child forked while `first` was live inherits the flock until its
        // immediate exec applies CLOEXEC, so an instantaneous retry can observe
        // that harmless transition window. Require bounded eventual release;
        // a genuine leaked descriptor still fails after the deadline.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let reacquired = loop {
            if let Some(lock) = try_acquire_instance_lock_at(&path) {
                break Some(lock);
            }
            if std::time::Instant::now() >= deadline {
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(reacquired.is_some(), "released lock stayed held after exec");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn instance_lock_rejects_a_symlink_without_touching_its_target() {
        use std::os::unix::fs::symlink;

        let root = scratch("instance-symlink");
        let path = root.join("instance.lock");
        let victim = root.join("victim.txt");
        write_private(&victim, b"keep me");
        symlink(&victim, &path).unwrap();

        assert!(try_acquire_instance_lock_at(&path).is_none());
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep me");
        assert!(std::fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn transient_inherited_lock_is_retried_until_exec_style_release() {
        let root = scratch("transient-inheritance");
        let path = root.join("instance.lock");
        let owner = try_acquire_instance_lock_at(&path).expect("first owner acquires lock");
        // A duplicated descriptor shares the open-file description — and its
        // flock — exactly like a forked pre-exec child would.
        let inherited = owner.try_clone().unwrap();
        drop(owner);
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(10));
            drop(inherited);
        });

        let replacement = try_acquire_instance_lock_at(&path)
            .expect("a transient inherited descriptor should be retried");

        releaser.join().unwrap();
        drop(replacement);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    struct ForkChild(libc::pid_t);

    #[cfg(unix)]
    impl Drop for ForkChild {
        fn drop(&mut self) {
            // SAFETY: the stored PID was returned by fork in this test. SIGKILL
            // guarantees a child blocked in pause exits, and waitpid reaps it.
            unsafe {
                let _ = libc::kill(self.0, libc::SIGKILL);
                let mut status = 0;
                while libc::waitpid(self.0, &mut status, 0) < 0
                    && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                {
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn forked_child_can_close_its_registered_instance_lock_copy() {
        let _registration = REGISTRATION.lock().unwrap();
        let root = scratch("fork-inheritance");
        let path = root.join("instance.lock");
        let file = try_acquire_instance_lock_at(&path).expect("first owner acquires lock");
        let owner = InstanceLock::register(file).expect("register the instance lock");
        use std::os::fd::{AsFd, AsRawFd};
        let inherited_fd = owner.as_fd().as_raw_fd();
        assert!(inherited_fd >= 0);

        let mut ready_pipe = [-1; 2];
        // SAFETY: ready_pipe points to two writable integers.
        assert_eq!(unsafe { libc::pipe(ready_pipe.as_mut_ptr()) }, 0);
        // SAFETY: both branches below restrict their post-fork work to raw
        // async-signal-safe syscalls until the child exits.
        let child_pid = unsafe { libc::fork() };
        assert!(child_pid >= 0, "fork failed");
        if child_pid == 0 {
            // SAFETY: these descriptors are inherited from the parent and the
            // child never returns into Rust or runs destructors.
            unsafe {
                libc::close(ready_pipe[0]);
                libc::close(inherited_fd);
                let marker = [1u8];
                libc::write(
                    ready_pipe[1],
                    marker.as_ptr().cast::<libc::c_void>(),
                    marker.len(),
                );
                loop {
                    libc::pause();
                }
            }
        }
        let _child = ForkChild(child_pid);

        // SAFETY: the parent owns both pipe descriptors after a successful
        // fork and waits for the child's one-byte close acknowledgement.
        unsafe {
            libc::close(ready_pipe[1]);
            let mut marker = [0u8];
            let read = loop {
                let result = libc::read(
                    ready_pipe[0],
                    marker.as_mut_ptr().cast::<libc::c_void>(),
                    marker.len(),
                );
                if result < 0
                    && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                {
                    continue;
                }
                break result;
            };
            libc::close(ready_pipe[0]);
            assert_eq!(read, 1);
        }

        drop(owner);
        let replacement = try_acquire_instance_lock_at(&path)
            .expect("the live forked child must not retain the lock");
        drop(InstanceLock::register(replacement).unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshots_without_split_field_still_deserialize() {
        let legacy = r#"{"version":1,"sessions":[{"cwd":"/tmp"}],"active_index":0}"#;
        let (snap, warnings) = decode_and_sanitize(legacy);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(snap.split.is_none());
        assert_eq!(snap.sessions.len(), 1);
    }

    #[test]
    fn tree_layout_round_trips_through_json() {
        // V[ 0, H[2, 1] ] — a genuinely nested tmux-style layout.
        let mut snap = SessionsSnapshot::new(
            vec![
                SessionSnapshot::default(),
                SessionSnapshot::default(),
                SessionSnapshot::default(),
            ],
            Some(1),
            vec![TabSnapshot {
                title: None,
                pinned: false,
                marked: false,
                private_title: true,
                presentation: None,
                tree: PaneTreeSnapshot::Split {
                    axis: "vertical".to_string(),
                    ratios: vec![0.6, 0.4],
                    children: vec![
                        PaneTreeSnapshot::Leaf { session: 0 },
                        PaneTreeSnapshot::Split {
                            axis: "horizontal".to_string(),
                            ratios: vec![0.5, 0.5],
                            children: vec![
                                PaneTreeSnapshot::Leaf { session: 2 },
                                PaneTreeSnapshot::Leaf { session: 1 },
                            ],
                        },
                    ],
                },
                focus: Some(1),
            }],
            Some(0),
        );
        let encoded = snap.encode().unwrap();
        let (back, warnings) = decode_and_sanitize(encoded.json());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(back.tabs.len(), 1);
        assert_eq!(back.tabs[0].focus, Some(1));
        assert!(back.tabs[0].private_title);
        assert_eq!(back.active_tab, Some(0));
        let PaneTreeSnapshot::Split { axis, children, .. } = back.tabs[0].tree.clone() else {
            panic!("expected a split at the root");
        };
        assert_eq!(axis, "vertical");
        assert_eq!(children.len(), 2);
        assert!(matches!(children[0], PaneTreeSnapshot::Leaf { session: 0 }));
        assert!(matches!(children[1], PaneTreeSnapshot::Split { .. }));
        // The compat field still carries the active tab's tree for old builds.
        assert!(back.tree.is_some());
    }

    #[test]
    fn a_v1_snapshot_has_no_tabs_and_migrates_from_tree() {
        let legacy = r#"{"version":1,"sessions":[{"cwd":null},{"cwd":null}],
            "active_index":1,
            "tree":{"kind":"split","axis":"vertical","ratios":[0.5,0.5],
                "children":[{"kind":"leaf","session":0},{"kind":"leaf","session":1}]}}"#;
        let (snap, warnings) = decode_and_sanitize(legacy);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(snap.tabs.is_empty());
        assert!(snap.active_tab.is_none());
        // The restore path turns this single tree into the first tab.
        assert!(snap.tree.is_some());
    }

    #[test]
    fn legacy_flat_split_field_still_deserializes() {
        // Old frost snapshots stored a single-axis `split` and no `tree`. Both
        // fields must round-trip so the restore path can fall back to `split`.
        let legacy = r#"{"version":1,"sessions":[{"cwd":null},{"cwd":null}],
            "active_index":0,
            "split":{"mode":"vertical","ratios":[0.35,0.65],"panes":[0,1],"focused":0}}"#;
        let (snap, warnings) = decode_and_sanitize(legacy);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(snap.tree.is_none());
        let split = snap.split.unwrap();
        assert_eq!(split.panes, vec![0, 1]);
        assert_eq!(split.mode, "vertical");
    }

    #[test]
    fn restored_structure_and_cwds_are_bounded_before_spawn_or_layout_conversion() {
        let root = scratch("sanitize");
        let path = root.join("session_history.json");
        let invalid_tree = PaneTreeSnapshot::Split {
            axis: "diagonal".to_string(),
            ratios: vec![1.0; 100],
            children: vec![PaneTreeSnapshot::Leaf { session: 0 }; 100],
        };
        let snapshot = SessionsSnapshot {
            version: 2,
            sessions: vec![
                SessionSnapshot {
                    cwd: Some("x".repeat(MAX_RESTORED_CWD_BYTES + 1)),
                    pane_history_id: None,
                };
                MAX_RESTORED_SESSIONS + 10
            ],
            active_index: Some(usize::MAX),
            split: None,
            tree: Some(invalid_tree.clone()),
            tabs: vec![
                TabSnapshot {
                    tree: invalid_tree,
                    focus: Some(0),
                    title: None,
                    pinned: false,
                    marked: false,
                    private_title: false,
                    presentation: None,
                };
                MAX_RESTORED_TABS + 10
            ],
            active_tab: Some(usize::MAX),
        };
        write_private(&path, serde_json::to_vec(&snapshot).unwrap());

        let SnapshotLoad::Loaded {
            snapshot: restored, ..
        } = SessionsSnapshot::load(&path)
        else {
            panic!("bounded valid JSON should load");
        };
        assert_eq!(restored.sessions.len(), MAX_RESTORED_SESSIONS);
        assert!(restored
            .sessions
            .iter()
            .all(|session| session.cwd.is_none()));
        assert_eq!(restored.active_index, Some(MAX_RESTORED_SESSIONS - 1));
        assert!(restored.tabs.is_empty());
        assert!(restored.tree.is_none());
        assert!(restored.active_tab.is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    /// Tab titles come from a text field and are drawn verbatim in the strip.
    /// A restored snapshot must not be able to smuggle control characters or an
    /// unbounded string into that label; pin/mark ride along unchanged.
    #[test]
    fn restored_tab_titles_are_bounded_and_control_free_while_flags_survive() {
        let root = scratch("tab-titles");
        let path = root.join("session_history.json");
        let tab = |title: Option<&str>, pinned: bool, marked: bool| TabSnapshot {
            tree: PaneTreeSnapshot::Leaf { session: 0 },
            focus: Some(0),
            title: title.map(str::to_string),
            pinned,
            marked,
            private_title: false,
            presentation: None,
        };
        let snapshot = SessionsSnapshot {
            version: 2,
            sessions: vec![SessionSnapshot::default()],
            active_index: Some(0),
            split: None,
            tree: None,
            tabs: vec![
                tab(Some("build"), true, false),
                tab(
                    Some(&"x".repeat(MAX_RESTORED_TAB_TITLE_BYTES + 1)),
                    false,
                    true,
                ),
                tab(Some("two\nlines"), false, false),
                tab(Some("   "), false, false),
            ],
            active_tab: Some(0),
        };
        write_private(&path, serde_json::to_vec(&snapshot).unwrap());

        let SnapshotLoad::Loaded {
            snapshot: restored, ..
        } = SessionsSnapshot::load(&path)
        else {
            panic!("bounded valid JSON should load");
        };
        assert_eq!(restored.tabs[0].title.as_deref(), Some("build"));
        assert!(restored.tabs[0].pinned);
        // Oversized, control-bearing, and blank titles all fall back to
        // "follow the session's own label".
        assert_eq!(restored.tabs[1].title, None);
        assert!(restored.tabs[1].marked);
        assert_eq!(restored.tabs[2].title, None);
        assert_eq!(restored.tabs[3].title, None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn tab_rename_draft_drops_controls_and_stays_inside_the_snapshot_envelope() {
        assert_eq!(bound_tab_title_draft("build\n\u{1b} me"), "build me");
        assert_eq!(bound_tab_title_draft("ok\u{202e}title"), "ok\u{fffd}title");
        assert!(!bound_tab_title_draft("x\u{2066}y").contains('\u{2066}'));
        assert!(bound_tab_title_draft("x\u{2066}y").contains('\u{fffd}'));
        let filled =
            bound_tab_title_draft(format!("{}y", "x".repeat(MAX_RESTORED_TAB_TITLE_BYTES)));
        assert_eq!(filled.len(), MAX_RESTORED_TAB_TITLE_BYTES);
        assert!(!filled.contains('y'));
        let overflow =
            bound_tab_title_draft(format!("{}z", "界".repeat(MAX_RESTORED_TAB_TITLE_BYTES)));
        assert!(overflow.len() <= MAX_RESTORED_TAB_TITLE_BYTES);
        assert!(overflow.is_char_boundary(overflow.len()));
        assert!(!overflow.contains('z'));
        let cwd = bound_tab_title_draft(format!("~/src/\u{202e}{}", "p".repeat(400)));
        assert!(!cwd.contains('\u{202e}'));
        assert!(cwd.contains('\u{fffd}'));
        assert!(cwd.len() <= MAX_RESTORED_TAB_TITLE_BYTES);
        assert!(cwd.starts_with("~/src/"));
    }

    #[test]
    fn restored_cwds_reject_visual_spoofing() {
        let root = scratch("cwd-bidi");
        let path = root.join("session_history.json");
        let snapshot = SessionsSnapshot {
            version: 2,
            sessions: vec![
                SessionSnapshot {
                    cwd: Some("/tmp/\u{202e}hidden".to_string()),
                    pane_history_id: None,
                },
                SessionSnapshot {
                    cwd: Some("/tmp/\u{200b}zwsp".to_string()),
                    pane_history_id: None,
                },
                SessionSnapshot {
                    cwd: Some("/tmp/safe".to_string()),
                    pane_history_id: None,
                },
            ],
            active_index: Some(0),
            split: None,
            tree: None,
            tabs: Vec::new(),
            active_tab: None,
        };
        write_private(&path, serde_json::to_vec(&snapshot).unwrap());

        let SnapshotLoad::Loaded {
            snapshot: restored, ..
        } = SessionsSnapshot::load(&path)
        else {
            panic!("bounded valid JSON should load");
        };
        assert_eq!(restored.sessions[0].cwd, None);
        assert_eq!(restored.sessions[1].cwd, None);
        assert_eq!(restored.sessions[2].cwd.as_deref(), Some("/tmp/safe"));
        let _ = std::fs::remove_dir_all(root);
    }

    /// Cf bidi overrides/isolates are not Cc, so the `is_control` check lets
    /// them through. Restored titles that still contain U+FFFD after ingest
    /// are discarded rather than drawn as a custom label.
    #[test]
    fn restored_tab_titles_reject_visual_spoofing() {
        let root = scratch("tab-titles-bidi");
        let path = root.join("session_history.json");
        let tab = |title: Option<&str>| TabSnapshot {
            tree: PaneTreeSnapshot::Leaf { session: 0 },
            focus: Some(0),
            title: title.map(str::to_string),
            pinned: false,
            marked: false,
            private_title: false,
            presentation: None,
        };
        let snapshot = SessionsSnapshot {
            version: 2,
            sessions: vec![SessionSnapshot::default()],
            active_index: Some(0),
            split: None,
            tree: None,
            tabs: vec![
                tab(Some("bu\u{202e}ild")),
                tab(Some(
                    "\u{2066}\u{2067}\u{2068}\u{2069}\u{061c}\u{200e}\u{200f}",
                )),
                tab(Some("\u{202a}build\u{202c}")),
            ],
            active_tab: Some(0),
        };
        write_private(&path, serde_json::to_vec(&snapshot).unwrap());

        let SnapshotLoad::Loaded {
            snapshot: restored, ..
        } = SessionsSnapshot::load(&path)
        else {
            panic!("bounded valid JSON should load");
        };
        assert_eq!(restored.tabs[0].title, None);
        assert_eq!(restored.tabs[1].title, None);
        assert_eq!(restored.tabs[2].title, None);
        assert!(persistable_tab_title("ok\u{202e}title").is_none());
        assert_eq!(persistable_tab_title("build").as_deref(), Some("build"));
        assert!(persistable_tab_title("   ").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    /// Snapshots written before the context menu existed have none of these
    /// fields; they must load as plain tabs rather than failing the parse.
    #[test]
    fn legacy_tab_snapshots_without_menu_state_still_load() {
        let root = scratch("legacy-tabs");
        let path = root.join("session_history.json");
        write_private(
            &path,
            br#"{"version":2,"sessions":[{"cwd":"/tmp"}],"active_index":0,
                 "tabs":[{"tree":{"kind":"leaf","session":0},"focus":0}],
                 "active_tab":0}"#,
        );

        let SnapshotLoad::Loaded {
            snapshot: restored, ..
        } = SessionsSnapshot::load(&path)
        else {
            panic!("legacy snapshot should load");
        };
        assert_eq!(restored.tabs.len(), 1);
        assert_eq!(restored.tabs[0].title, None);
        assert!(!restored.tabs[0].pinned);
        assert!(!restored.tabs[0].marked);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn bounded_decoder_caps_wide_sessions_tabs_ratios_and_trees_before_ownership() {
        let sessions = std::iter::repeat_n(r#"{"cwd":"/tmp"}"#, 400)
            .collect::<Vec<_>>()
            .join(",");
        let ratios = std::iter::repeat_n("0.5", 200)
            .collect::<Vec<_>>()
            .join(",");
        let tree = format!(
            r#"{{"kind":"split","axis":"vertical","ratios":[{ratios}],
                 "children":[{{"kind":"leaf","session":0}},{{"kind":"leaf","session":1}}]}}"#
        );
        let tab = format!(r#"{{"tree":{tree},"focus":0}}"#);
        let tabs = std::iter::repeat_n(tab, 80).collect::<Vec<_>>().join(",");
        let json = format!(
            r#"{{"version":2,"sessions":[{sessions}],
                 "split":{{"mode":"horizontal","ratios":[{ratios}],"panes":[0,1],"focused":0}},
                 "tree":{tree},"tabs":[{tabs}],"active_tab":0}}"#
        );
        assert!(json.len() < MAX_SNAPSHOT_BYTES as usize);

        let (snapshot, warnings) = decode_and_sanitize(&json);

        assert_eq!(snapshot.sessions.len(), MAX_RESTORED_SESSIONS);
        assert!(snapshot.sessions.capacity() <= MAX_RESTORED_SESSIONS);
        assert_eq!(snapshot.tabs.len(), MAX_RESTORED_TABS);
        assert!(snapshot.tabs.capacity() <= MAX_RESTORED_TABS);
        let assert_tree_capacity = |tree: &PaneTreeSnapshot| {
            let PaneTreeSnapshot::Split {
                ratios, children, ..
            } = tree
            else {
                panic!("expected a split");
            };
            assert!(ratios.capacity() <= MAX_RESTORED_PANES_PER_TAB);
            assert!(children.capacity() <= MAX_RESTORED_PANES_PER_TAB);
        };
        assert_tree_capacity(snapshot.tree.as_ref().unwrap());
        for tab in &snapshot.tabs {
            assert_tree_capacity(&tab.tree);
        }
        let split = snapshot.split.as_ref().unwrap();
        assert!(split.ratios.capacity() <= MAX_RESTORED_PANES_PER_TAB);
        assert!(split.panes.capacity() <= MAX_RESTORED_PANES_PER_TAB);
        assert!(warnings
            .iter()
            .any(|warning| warning.contains("restored only the first")));
        assert!(warnings.iter().any(|warning| warning.contains("layout")));
    }

    #[test]
    fn surplus_sessions_and_ratios_are_schema_validated_without_being_retained() {
        let sessions = std::iter::repeat_n(r#"{"cwd":null}"#, MAX_RESTORED_SESSIONS)
            .chain(std::iter::once(r#"{"cwd":7}"#))
            .collect::<Vec<_>>()
            .join(",");
        let invalid_session = format!(r#"{{"version":2,"sessions":[{sessions}]}}"#);
        assert!(decode_bounded_snapshot(&invalid_session).is_err());

        let ratios = std::iter::repeat_n("0.5", MAX_RESTORED_PANES_PER_TAB)
            .chain(std::iter::once(r#""wrong""#))
            .collect::<Vec<_>>()
            .join(",");
        let invalid_ratio = format!(
            r#"{{"version":2,"sessions":[{{"cwd":null}}],"tabs":[
                {{"tree":{{"kind":"split","axis":"vertical","ratios":[{ratios}],
                    "children":[{{"kind":"leaf","session":0}},{{"kind":"leaf","session":0}}]}}}}
            ]}}"#
        );
        let (snapshot, warnings) = decode_and_sanitize(&invalid_ratio);
        assert!(snapshot.tabs.is_empty());
        assert!(warnings.iter().any(|warning| warning.contains("layout")));
    }

    #[test]
    fn unsupported_version_short_circuits_before_scanning_a_later_payload() {
        // The tail is deliberately malformed. Once a leading future version is
        // known, neither raw arrays nor optional layouts should be inspected.
        let error = decode_bounded_snapshot(r#"{"version":99,"sessions":["#)
            .unwrap_err()
            .to_string();
        assert!(error.contains("unsupported session snapshot version 99"));

        // A postfixed version cannot avoid the envelope scan, but still wins
        // over layout decoding once the valid raw envelope has been collected.
        let error = decode_bounded_snapshot(
            r#"{"sessions":[],"tree":{"kind":"split","axis":7},"version":99}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("unsupported session snapshot version 99"));
    }

    #[test]
    fn required_known_fields_remain_strict_while_long_unknown_keys_are_ignored() {
        for invalid in [
            r#"{"version":2,"version":2,"sessions":[]}"#,
            r#"{"version":2}"#,
            r#"{"version":2,"sessions":{}}"#,
            r#"{"version":2,"sessions":[{"cwd":1}]}"#,
            r#"{"version":2,"sessions":[{"cwd":null,"cwd":null}]}"#,
            r#"{"version":2,"sessions":[],"active_index":"zero"}"#,
        ] {
            assert!(
                decode_bounded_snapshot(invalid).is_err(),
                "accepted invalid known field: {invalid}"
            );
        }

        let unknown = "x".repeat(8 * 1024);
        let json = format!(
            r#"{{"version":2,"sessions":[{{"cwd":"/tmp","{unknown}":true}}],
                "tabs":[{{"tree":{{"kind":"leaf","session":0,"{unknown}":[1,2,3]}},
                           "{unknown}":{{"nested":true}}}}],
                "{unknown}":"ignored"}}"#
        );
        let (snapshot, warnings) = decode_and_sanitize(&json);
        assert_eq!(snapshot.sessions[0].cwd.as_deref(), Some("/tmp"));
        assert_eq!(snapshot.tabs.len(), 1);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn tab_decode_is_transactional_and_keeps_valid_neighbors() {
        let json = r#"{
            "version": 2,
            "sessions": [{"cwd": "/a"}, {"cwd": "/b"}],
            "tabs": [
                {"tree": {"kind": "leaf", "session": 0}, "title": "first"},
                {"title": "missing tree"},
                {"tree": {"kind": "split", "axis": "vertical",
                          "children": [{"kind": "leaf", "session": 0}] }},
                {"tree": {"kind": "leaf", "session": 1}, "title": "last"}
            ],
            "active_tab": 3
        }"#;

        let (snapshot, warnings) = decode_and_sanitize(json);

        assert_eq!(snapshot.tabs.len(), 2);
        assert_eq!(snapshot.tabs[0].title.as_deref(), Some("first"));
        assert_eq!(snapshot.tabs[1].title.as_deref(), Some("last"));
        assert!(matches!(
            snapshot.tabs[1].tree,
            PaneTreeSnapshot::Leaf { session: 1 }
        ));
        assert_eq!(snapshot.active_tab, Some(1));
        assert!(warnings.iter().any(|warning| warning.contains("layout")));
    }

    #[test]
    fn active_tab_tracks_its_input_identity_across_transactional_discards() {
        let invalid = r#"{"title":"invalid: no tree"}"#;
        let first = r#"{"tree":{"kind":"leaf","session":0},"title":"first"}"#;
        let second = r#"{"tree":{"kind":"leaf","session":1},"title":"second"}"#;

        let before_active = format!(
            r#"{{"version":2,"sessions":[{{"cwd":null}},{{"cwd":null}}],
                "tabs":[{invalid},{first},{second}],"active_tab":1}}"#
        );
        let (snapshot, _) = decode_and_sanitize(&before_active);
        assert_eq!(snapshot.tabs.len(), 2);
        assert_eq!(snapshot.active_tab, Some(0));
        assert_eq!(snapshot.tabs[0].title.as_deref(), Some("first"));

        let active_itself = format!(
            r#"{{"version":2,"sessions":[{{"cwd":null}},{{"cwd":null}}],
                "tabs":[{first},{invalid},{second}],"active_tab":1}}"#
        );
        let (snapshot, warnings) = decode_and_sanitize(&active_itself);
        assert_eq!(snapshot.tabs.len(), 2);
        assert_eq!(
            snapshot.active_tab,
            Some(1),
            "the first surviving tab after the discarded active tab wins"
        );
        assert_eq!(snapshot.tabs[1].title.as_deref(), Some("second"));
        assert!(warnings
            .iter()
            .any(|warning| warning.contains("active tab index")));
    }

    #[test]
    fn invalid_optional_tabs_and_tree_warn_then_fall_back_to_legacy_split() {
        let json = r#"{
            "version": 1,
            "sessions": [{"cwd": null}, {"cwd": null}],
            "tabs": {"not": "an array"},
            "tree": {"kind": "split", "axis": "diagonal",
                     "children": [{"kind": "leaf", "session": 0},
                                  {"kind": "leaf", "session": 1}]},
            "split": {"mode": "vertical", "ratios": [0.35, 0.65],
                      "panes": [0, 1], "focused": 1}
        }"#;

        let (snapshot, warnings) = decode_and_sanitize(json);

        assert!(snapshot.tabs.is_empty());
        assert!(snapshot.tree.is_none());
        assert_eq!(snapshot.split.as_ref().unwrap().panes, vec![0, 1]);
        assert!(warnings.iter().any(|warning| warning.contains("layout")));
        assert!(warnings
            .iter()
            .any(|warning| warning.contains("legacy pane layout")));
    }

    #[test]
    fn a_deep_late_tab_is_dropped_without_losing_valid_tabs_after_it() {
        let leaf = r#"{"kind":"leaf","session":0}"#;
        let mut deep = leaf.to_string();
        for _ in 0..=MAX_RESTORED_LAYOUT_DEPTH {
            deep = format!(r#"{{"kind":"split","axis":"vertical","children":[{deep},{leaf}]}}"#);
        }
        let json = format!(
            r#"{{"version":2,"sessions":[{{"cwd":null}}],"tabs":[
                {{"tree":{leaf},"title":"before"}},
                {{"tree":{deep},"title":"discarded"}},
                {{"tree":{leaf},"title":"after"}}
            ]}}"#
        );
        assert!(json.len() < MAX_SNAPSHOT_BYTES as usize);

        let (snapshot, warnings) = decode_and_sanitize(&json);

        assert_eq!(snapshot.tabs.len(), 2);
        assert_eq!(snapshot.tabs[0].title.as_deref(), Some("before"));
        assert_eq!(snapshot.tabs[1].title.as_deref(), Some("after"));
        assert!(warnings.iter().any(|warning| warning.contains("layout")));
    }

    #[test]
    fn bounded_decoder_preserves_v1_v2_defaults_and_charges_cumulative_text() {
        let v1 = r#"{"version":1,"sessions":[{"cwd":"/tmp"}],"active_index":0,
            "split":{"mode":"vertical","panes":[0,0],"focused":0}}"#;
        let (v1, warnings) = decode_and_sanitize(v1);
        assert!(v1.tabs.is_empty());
        assert!(v1.tree.is_none());
        assert!(v1.split.is_some());
        assert!(warnings.is_empty(), "{warnings:?}");

        let v2 = r#"{"version":2,"sessions":[{"cwd":null}],
            "tabs":[{"tree":{"kind":"leaf","session":0}}]}"#;
        let (v2, warnings) = decode_and_sanitize(v2);
        assert_eq!(v2.tabs.len(), 1);
        assert_eq!(v2.tabs[0].focus, None);
        assert_eq!(v2.tabs[0].title, None);
        assert!(!v2.tabs[0].pinned);
        assert!(!v2.tabs[0].marked);
        assert!(warnings.is_empty(), "{warnings:?}");

        let error = decode_bounded_snapshot_with_text_budget(
            r#"{"version":2,"sessions":[{"cwd":"12345678"},{"cwd":"abcdefgh"}]}"#,
            12,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("cumulative text budget"), "{error}");
    }

    #[test]
    fn future_snapshot_versions_are_preserved_as_unreadable() {
        let root = scratch("future-version");
        let path = root.join("session_history.json");
        write_private(&path, br#"{"version":99,"sessions":[{"cwd":"/tmp"}]}"#);

        assert!(matches!(
            SessionsSnapshot::load(&path),
            SnapshotLoad::Unreadable(reason) if reason.contains("unsupported")
        ));
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    fn leaf(session: usize) -> PaneTreeSnapshot {
        PaneTreeSnapshot::Leaf { session }
    }

    fn tab(tree: PaneTreeSnapshot, focus: Option<usize>) -> TabSnapshot {
        TabSnapshot {
            tree,
            focus,
            title: None,
            pinned: false,
            marked: false,
            private_title: false,
            presentation: None,
        }
    }

    fn tree_sessions(tree: &PaneTreeSnapshot) -> Vec<usize> {
        match tree {
            PaneTreeSnapshot::Leaf { session } => vec![*session],
            PaneTreeSnapshot::Split { children, .. } => {
                children.iter().flat_map(tree_sessions).collect()
            }
        }
    }

    #[test]
    fn over_budget_save_keeps_active_split_and_reordered_tabs_without_dangling_references() {
        // Tabs are in reverse session order. The last tab has two eligible
        // panes beyond the cap, with a runtime-only pane between them.
        let mut keep = vec![true; 36];
        keep[34] = false;
        let active_tree = PaneTreeSnapshot::Split {
            axis: "vertical".into(),
            ratios: vec![0.2, 0.5, 0.3],
            children: vec![leaf(35), leaf(34), leaf(33)],
        };
        assert_eq!(
            limit_saved_sessions(&mut keep, &tree_sessions(&active_tree)),
            3
        );
        assert_eq!(&keep[29..], &[true, false, false, false, true, false, true]);
        let mut tabs: Vec<_> = (0..33).rev().map(|i| tab(leaf(i), Some(i))).collect();
        let mut active = tab(active_tree, Some(35));
        active.title = Some("工作区".into());
        active.private_title = true;
        active.marked = true;
        tabs.push(active);
        let sessions = (0..36)
            .map(|i| SessionSnapshot {
                cwd: Some(format!("/project-{i}")),
                pane_history_id: None,
            })
            .collect();
        let pruned = prune_sessions(sessions, tabs, Some(35), Some(33), &keep);
        let mut snapshot = SessionsSnapshot::new(
            pruned.sessions,
            pruned.active_index,
            pruned.tabs,
            pruned.active_tab,
        );
        let encoded = snapshot.encode().unwrap();
        assert!(encoded.warnings.is_empty());
        let (back, report) = decoded_report(encoded.json());
        assert!(report.is_empty());
        assert_eq!(back.sessions.len(), MAX_RESTORED_SESSIONS);
        assert_eq!(back.sessions[31].cwd.as_deref(), Some("/project-35"));
        assert_eq!(back.sessions[30].cwd.as_deref(), Some("/project-33"));
        assert_eq!(back.tabs.len(), 31);
        assert_eq!(back.active_tab, Some(30));
        assert_eq!(back.active_index, Some(31));
        assert_eq!(back.tabs[0].focus, Some(29));
        let current = &back.tabs[30];
        assert_eq!(current.focus, back.active_index);
        assert_eq!(current.title.as_deref(), Some("工作区"));
        assert!(current.private_title && current.marked);
        assert_eq!(tree_sessions(&current.tree), vec![31, 30]);
        assert_eq!(tree_sessions(back.tree.as_ref().unwrap()), vec![31, 30]);
        let PaneTreeSnapshot::Split { ratios, .. } = &current.tree else {
            panic!("expected surviving split");
        };
        assert_eq!(ratios, &[0.2, 0.3]);
        let mut leaves: Vec<_> = back
            .tabs
            .iter()
            .flat_map(|tab| tree_sessions(&tab.tree))
            .collect();
        leaves.sort_unstable();
        assert_eq!(leaves, (0..MAX_RESTORED_SESSIONS).collect::<Vec<_>>());
    }

    #[test]
    fn save_budget_counts_only_eligible_sessions_and_never_reenables_exclusions() {
        let mut keep = vec![true; MAX_RESTORED_SESSIONS + 1];
        keep[0] = false;
        let before = keep.clone();
        assert_eq!(limit_saved_sessions(&mut keep, &[0, 1]), 0);
        assert_eq!(keep, before);
        keep.push(true);
        assert_eq!(limit_saved_sessions(&mut keep, &[]), 1);
        assert_eq!(&keep[..before.len()], before);
        assert_eq!(keep.last(), Some(&false));
    }

    #[test]
    fn excluded_active_pane_follows_the_surviving_split_instead_of_session_zero() {
        let split = PaneTreeSnapshot::Split {
            axis: "horizontal".into(),
            ratios: vec![0.5, 0.5],
            children: vec![leaf(1), leaf(2)],
        };
        let pruned = prune_sessions(
            vec![SessionSnapshot::default(); 3],
            vec![tab(leaf(0), Some(0)), tab(split, Some(1))],
            Some(1),
            Some(1),
            &[true, false, true],
        );
        assert_eq!(pruned.active_tab, Some(1));
        assert_eq!(pruned.tabs[1].focus, Some(1));
        assert_eq!(pruned.active_index, pruned.tabs[1].focus);
    }

    #[test]
    fn failed_restores_remap_all_snapshot_formats_and_active_identity() {
        let mut snapshot = SessionsSnapshot::new(
            (0..4)
                .map(|index| SessionSnapshot {
                    cwd: Some(format!("/session-{index}")),
                    pane_history_id: None,
                })
                .collect(),
            Some(2),
            (0..4)
                .map(|index| {
                    let mut tab = tab(leaf(index), Some(index));
                    tab.title = Some(format!("tab-{index}"));
                    tab
                })
                .collect(),
            Some(2),
        );
        snapshot.tree = Some(PaneTreeSnapshot::Split {
            axis: "vertical".into(),
            ratios: vec![0.1, 0.2, 0.3, 0.4],
            children: (0..4).map(leaf).collect(),
        });
        snapshot.split = Some(SplitSnapshot {
            mode: "vertical".into(),
            ratios: vec![0.1, 0.2, 0.3, 0.4],
            panes: vec![0, 1, 2, 3],
            focused: 2,
        });
        snapshot.retain_restored_sessions(&[false, true, true, false]);
        assert_eq!(snapshot.sessions.len(), 2);
        assert_eq!(snapshot.sessions[0].cwd.as_deref(), Some("/session-1"));
        assert_eq!(snapshot.active_index, Some(1));
        assert_eq!(snapshot.active_tab, Some(1));
        assert_eq!(snapshot.tabs.len(), 2);
        assert_eq!(snapshot.tabs[1].title.as_deref(), Some("tab-2"));
        assert_eq!(snapshot.tabs[1].focus, Some(1));
        assert!(matches!(
            snapshot.tabs[1].tree,
            PaneTreeSnapshot::Leaf { session: 1 }
        ));
        let PaneTreeSnapshot::Split {
            children, ratios, ..
        } = snapshot.tree.unwrap()
        else {
            panic!("surviving split")
        };
        assert_eq!(children.len(), 2);
        assert_eq!(ratios, vec![0.2, 0.3]);
        assert!(matches!(children[0], PaneTreeSnapshot::Leaf { session: 0 }));
        assert!(matches!(children[1], PaneTreeSnapshot::Leaf { session: 1 }));
        let split = snapshot.split.unwrap();
        assert_eq!(split.panes, vec![0, 1]);
        assert_eq!(split.ratios, vec![0.2, 0.3]);
        assert_eq!(split.focused, 1);
    }

    #[test]
    fn missing_restored_active_tab_follows_the_session_including_orphans() {
        let mut snapshot = SessionsSnapshot::new(
            (0..3).map(|_| SessionSnapshot::default()).collect(),
            Some(2),
            vec![tab(leaf(0), Some(0))],
            Some(0),
        );
        snapshot.retain_restored_sessions(&[false, true, true]);
        assert_eq!(snapshot.active_index, Some(1));
        assert_eq!(snapshot.active_tab, None);
        assert!(snapshot.tabs.is_empty());
        assert!(snapshot.tree.is_none());

        let mut snapshot = SessionsSnapshot::new(
            (0..3).map(|_| SessionSnapshot::default()).collect(),
            Some(2),
            vec![tab(leaf(0), Some(0)), tab(leaf(2), Some(2))],
            None,
        );
        snapshot.retain_restored_sessions(&[true, true, true]);
        assert_eq!(snapshot.active_tab, None);
        assert_eq!(snapshot.active_index, Some(2));
    }

    #[test]
    fn all_failed_restores_clear_every_saved_reference() {
        let mut snapshot = SessionsSnapshot::new(
            vec![SessionSnapshot::default()],
            Some(0),
            vec![tab(leaf(0), Some(0))],
            Some(0),
        );
        snapshot.split = Some(SplitSnapshot {
            mode: "vertical".into(),
            ratios: vec![],
            panes: vec![0, 1],
            focused: 0,
        });
        snapshot.retain_restored_sessions(&[]);
        assert!(snapshot.sessions.is_empty());
        assert!(snapshot.tabs.is_empty());
        assert!(snapshot.tree.is_none());
        assert!(snapshot.split.is_none());
        assert_eq!(snapshot.active_index, None);
        assert_eq!(snapshot.active_tab, None);
    }

    #[test]
    fn prune_sessions_is_identity_when_everything_is_kept() {
        let sessions = vec![
            SessionSnapshot::default(),
            SessionSnapshot {
                cwd: Some("/tmp".to_string()),
                pane_history_id: None,
            },
        ];
        let tabs = vec![
            tab(leaf(0), Some(0)),
            tab(
                PaneTreeSnapshot::Split {
                    axis: "vertical".to_string(),
                    ratios: vec![0.25, 0.75],
                    children: vec![leaf(0), leaf(1)],
                },
                Some(1),
            ),
        ];
        let pruned = prune_sessions(sessions, tabs, Some(1), Some(1), &[true, true]);
        assert_eq!(pruned.sessions.len(), 2);
        assert_eq!(pruned.active_index, Some(1));
        assert_eq!(pruned.active_tab, Some(1));
        assert_eq!(tree_sessions(&pruned.tabs[1].tree), vec![0, 1]);
        assert_eq!(pruned.tabs[1].focus, Some(1));
        match &pruned.tabs[1].tree {
            PaneTreeSnapshot::Split { ratios, .. } => {
                assert_eq!(ratios, &vec![0.25, 0.75]);
            }
            _ => panic!("split must survive identity pruning"),
        }
    }

    #[test]
    fn prune_sessions_remaps_leaves_focus_and_active_indices() {
        // 会话 1 是任务终端，被剔除；会话 2 顺移为 1。
        let sessions = vec![
            SessionSnapshot::default(),
            SessionSnapshot::default(),
            SessionSnapshot {
                cwd: Some("/work".to_string()),
                pane_history_id: None,
            },
        ];
        let tabs = vec![
            tab(leaf(0), Some(0)),
            tab(
                PaneTreeSnapshot::Split {
                    axis: "horizontal".to_string(),
                    ratios: vec![0.5, 0.5],
                    children: vec![leaf(1), leaf(2)],
                },
                Some(2),
            ),
        ];
        let pruned = prune_sessions(sessions, tabs, Some(2), Some(1), &[true, false, true]);
        assert_eq!(pruned.sessions.len(), 2);
        assert_eq!(pruned.sessions[1].cwd.as_deref(), Some("/work"));
        // 只剩一个幸存子节点的 Split 塌缩成叶子，焦点重映射到新下标。
        assert_eq!(tree_sessions(&pruned.tabs[1].tree), vec![1]);
        assert!(matches!(
            pruned.tabs[1].tree,
            PaneTreeSnapshot::Leaf { session: 1 }
        ));
        assert_eq!(pruned.tabs[1].focus, Some(1));
        assert_eq!(pruned.active_index, Some(1));
        assert_eq!(pruned.active_tab, Some(1));
    }

    #[test]
    fn prune_sessions_drops_tabs_left_without_panes_and_repairs_focus() {
        let sessions = vec![SessionSnapshot::default(), SessionSnapshot::default()];
        // 标签页 0 只含被剔除的会话 0，整体移除；标签页 1 的焦点恰好指向
        // 被剔除的会话，回退到幸存树的第一个叶子。
        let tabs = vec![
            tab(leaf(0), Some(0)),
            tab(
                PaneTreeSnapshot::Split {
                    axis: "vertical".to_string(),
                    ratios: vec![0.5, 0.5],
                    children: vec![leaf(0), leaf(1)],
                },
                Some(0),
            ),
        ];
        let pruned = prune_sessions(sessions, tabs, Some(0), Some(0), &[false, true]);
        assert_eq!(pruned.sessions.len(), 1);
        assert_eq!(pruned.tabs.len(), 1);
        assert_eq!(tree_sessions(&pruned.tabs[0].tree), vec![0]);
        assert_eq!(pruned.tabs[0].focus, Some(0));
        // 活动会话/标签页都被剔除时回退到第一个幸存者。
        assert_eq!(pruned.active_index, Some(0));
        assert_eq!(pruned.active_tab, Some(0));
    }

    #[test]
    fn prune_sessions_handles_every_session_excluded() {
        let sessions = vec![SessionSnapshot::default()];
        let tabs = vec![tab(leaf(0), Some(0))];
        let pruned = prune_sessions(sessions, tabs, Some(0), Some(0), &[false]);
        assert!(pruned.sessions.is_empty());
        assert!(pruned.tabs.is_empty());
        assert_eq!(pruned.active_index, None);
        assert_eq!(pruned.active_tab, None);
    }

    #[test]
    fn prune_sessions_fails_closed_on_a_short_keep_list() {
        let sessions = vec![SessionSnapshot::default(), SessionSnapshot::default()];
        let tabs = vec![tab(leaf(0), Some(0)), tab(leaf(1), Some(1))];
        // keep 只覆盖第一个会话：其余一律剔除，绝不误留。
        let pruned = prune_sessions(sessions, tabs, Some(1), Some(1), &[true]);
        assert_eq!(pruned.sessions.len(), 1);
        assert_eq!(pruned.tabs.len(), 1);
        assert_eq!(pruned.active_index, Some(0));
        assert_eq!(pruned.active_tab, Some(0));
    }
}
