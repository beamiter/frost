//! Kitty 图像协议：图像仓库、放置、删除与协议应答。
//!
//! 协议的结构部分——控制数据解析、`m=1` 分块重组、base64 解码、原始格式长度
//! 校验以及 PNG IHDR 嗅探——住在 [`jterm_core::kitty_graphics`]（anvil/2/3/4
//! 共用一份）。本模块只保留必须依赖解码器或终端状态的东西：图像仓库、放置、
//! 删除，以及把 `jterm_core` 的类型化错误翻译成线上应答的 responder。
//!
//! 内存预算取 [`Caps::SCREEN`]（64 MiB 编码 / 64 MiB 解码 / 16384 像素边长 /
//! 16 KiB 控制段 / 64 MiB 全部在途分块）。

#[path = "stream_preroll.rs"]
mod stream_preroll;
pub(crate) use stream_preroll::StreamPreroll;

use jterm_core::kitty_graphics as protocol;
use jterm_core::kitty_graphics::{Action, Assembled, Assembler, Caps, Command, Format, Step};
use jterm_engine::RawRowId;
use std::collections::HashMap;

/// 本终端使用的协议预算：屏幕型终端（一张图可能铺满整个窗口）。
const CAPS: Caps = Caps::SCREEN;

const MAX_KITTY_IMAGES: usize = 100;
const MAX_KITTY_CACHE_MB: u64 = 256;
const MAX_KITTY_PLACEMENTS: usize = 1024;
/// 同时在途的分块 `a=T` 上传数量上限。核心按字节给在途分块封顶，一个只发空
/// 分块的客户端仍能开出任意多个槽位，所以这里另外给放置控制记账封顶。
const MAX_CHUNKED_PLACEMENTS: usize = 64;
/// 未被 PTY 取走的应答上限；超过后丢弃新应答而不是无界增长。
const MAX_PENDING_RESPONSE_BYTES: usize = 64 * 1024;
/// 应答里回显的错误文本长度上限。
const MAX_RESPONSE_MESSAGE_CHARS: usize = 160;

fn bound_protocol_message(message: &str) -> String {
    message
        .chars()
        .filter_map(|character| {
            if character.is_control() {
                None
            } else if jterm_core::review_input::is_visual_spoofing_character(character) {
                Some('\u{fffd}')
            } else {
                Some(character)
            }
        })
        .take(MAX_RESPONSE_MESSAGE_CHARS)
        .collect()
}

/// Kitty images own RGBA8 in `data`. OSC images borrow a playback sample.
#[derive(Clone)]
pub struct KittyImage {
    pub(crate) stream: Option<std::sync::Arc<StreamPreroll>>,
    pub(crate) playback: Option<std::sync::Arc<jterm_core::inline_media::Playback>>,
    /// Monotonic content version used by the renderer cache. Re-transmitting an
    /// id must invalidate a same-sized GPU texture too.
    pub generation: u64,
    #[allow(dead_code)]
    pub format: Format,
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

// Keep existing Kitty replay snapshots stable. Debugging an animation
// reports the playback metadata without formatting its individual frames.
impl std::fmt::Debug for KittyImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut image = f.debug_struct("KittyImage");
        image
            .field("generation", &self.generation)
            .field("format", &self.format)
            .field("width", &self.width)
            .field("height", &self.height);
        if let Some(playback) = &self.playback {
            image.field("playback", playback);
        } else {
            image.field("data", &self.data);
        }
        image.finish()
    }
}

/// 一次图像放置。
///
/// 屏幕位置来自命令抵达时的光标格（`col`/`row`）——协议里 `x=`/`y=` **不是**
/// 屏幕坐标，而是裁剪源图的像素偏移，见 `src_x`/`src_y`。
#[derive(Clone)]
pub struct KittyPlacement {
    pub image_id: u32,
    pub placement_id: Option<u32>,
    /// 左上角所在的屏幕列（命令抵达时的光标列）。
    pub col: u32,
    /// 左上角所在的屏幕行（命令抵达时的光标行）。
    pub row: u32,
    /// Placement anchor in the terminal's absolute buffer coordinates. The
    /// renderer still consumes `row`; block/history lifecycle operations use
    /// this stable coordinate to remove or rebase images with their text.
    pub buffer_row: usize,
    // Alternate images follow the rows occupied at placement time. Primary
    // images still use the retained history's absolute coordinate.
    alternate_rows: Option<Box<[RawRowId]>>,
    /// 占用的单元格列数（`c=`）。
    pub cols: u32,
    /// 占用的单元格行数（`r=`）。
    pub rows: u32,
    /// `x=`：源图裁剪起点的像素列。
    pub src_x: u32,
    /// `y=`：源图裁剪起点的像素行。
    pub src_y: u32,
    /// `w=`：源图裁剪宽度；`None`（含 `w=0`）表示一直到右边缘。
    pub src_width: Option<u32>,
    /// `h=`：源图裁剪高度；`None`（含 `h=0`）表示一直到下边缘。
    pub src_height: Option<u32>,
    pub z_index: i32,
}

impl KittyPlacement {
    pub fn alternate_rows(&self) -> Option<&[RawRowId]> {
        self.alternate_rows.as_deref()
    }

    pub fn is_on_screen(&self, alternate: bool) -> bool {
        self.alternate_rows.is_some() == alternate
    }
}

impl std::fmt::Debug for KittyPlacement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut record = f.debug_struct("KittyPlacement");
        record
            .field("image_id", &self.image_id)
            .field("placement_id", &self.placement_id)
            .field("col", &self.col)
            .field("row", &self.row)
            .field("buffer_row", &self.buffer_row)
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .field("src_x", &self.src_x)
            .field("src_y", &self.src_y)
            .field("src_width", &self.src_width)
            .field("src_height", &self.src_height)
            .field("z_index", &self.z_index);
        if let Some(rows) = &self.alternate_rows {
            record.field("alternate_rows", rows);
        }
        record.finish()
    }
}

pub(crate) fn alternate_anchor_row(grid: &[RawRowId], anchor: &[RawRowId]) -> Option<usize> {
    let first = anchor.first().filter(|id| id.is_tracked())?;
    let row = grid.iter().position(|id| id == first)?;
    (anchor.iter().all(|id| id.is_tracked()) && grid[row..].starts_with(anchor)).then_some(row)
}

/// 源图裁剪矩形，已对图像尺寸做过夹取。
pub type Crop = (u32, u32, u32, u32);

/// 把一次放置的 `x=`/`y=`/`w=`/`h=` 夹取到图像范围内。
///
/// 返回 `None` 表示裁剪矩形整体落在图像之外——这样的放置没有任何像素可画。
pub fn placement_crop(image: &KittyImage, placement: &KittyPlacement) -> Option<Crop> {
    if placement.src_x >= image.width || placement.src_y >= image.height {
        return None;
    }
    let available_width = image.width - placement.src_x;
    let available_height = image.height - placement.src_y;
    let width = placement
        .src_width
        .unwrap_or(available_width)
        .min(available_width);
    let height = placement
        .src_height
        .unwrap_or(available_height)
        .min(available_height);
    (width > 0 && height > 0).then_some((placement.src_x, placement.src_y, width, height))
}

/// 从图像的 RGBA 缓冲里复制出裁剪矩形。整图裁剪走克隆快路径。
#[cfg(test)]
pub fn crop_rgba(image: &KittyImage, crop: Crop) -> Vec<u8> {
    crop_frame(image, &image.data, crop)
}

pub fn crop_frame(image: &KittyImage, data: &[u8], crop: Crop) -> Vec<u8> {
    let (x, y, width, height) = crop;
    if x == 0 && y == 0 && width == image.width && height == image.height {
        return data.to_vec();
    }
    let stride = image.width as usize * 4;
    let row_bytes = width as usize * 4;
    let mut out = Vec::with_capacity(row_bytes * height as usize);
    for row in 0..height as usize {
        let start = (y as usize + row) * stride + x as usize * 4;
        let end = start + row_bytes;
        if end <= data.len() {
            out.extend_from_slice(&data[start..end]);
        }
    }
    out
}

/// 一条命令的失败：上报给客户端的 kitty 错误码 + 人类可读文本。
#[derive(Debug)]
struct Failure {
    code: &'static str,
    message: String,
}

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new("EINVAL", message)
    }

    fn missing(message: impl Into<String>) -> Self {
        Self::new("ENOENT", message)
    }
}

impl From<protocol::Error> for Failure {
    /// `jterm_core` 只给结构化错误；线上错误码是 responder 的策略，由这里决定。
    fn from(error: protocol::Error) -> Self {
        let code = match error {
            protocol::Error::NotSupported(_) => "ENOTSUP",
            protocol::Error::Invalid(_) | protocol::Error::TooLarge => "EINVAL",
        };
        Self::new(code, error.to_string())
    }
}

/// 一条命令处理完之后要不要应答、以及应答给谁。
#[derive(Debug)]
enum Reply {
    /// 无需应答：分块还没结束，或者这个负载根本不是图像命令。
    Silent,
    /// 命令成功，按这些控制字段回 `OK`。
    Ok(ResponseTarget),
}

/// 应答的收件人：`i=` / `I=` / `p=` / `q=`。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ResponseTarget {
    image_id: Option<u32>,
    image_number: Option<u32>,
    placement_id: Option<u32>,
    quiet: u8,
    quiet_specified: bool,
}

impl ResponseTarget {
    fn from_command(command: &Command<'_>) -> Self {
        Self {
            image_id: command.id,
            image_number: command.number,
            placement_id: command.placement,
            quiet: command.quiet,
            quiet_specified: command.get("q").is_some(),
        }
    }

    fn from_assembled(assembled: &Assembled) -> Self {
        Self {
            image_id: assembled.id,
            image_number: assembled.number,
            placement_id: assembled.placement,
            quiet: assembled.quiet,
            quiet_specified: true,
        }
    }

    /// 从一段可能压根解析不了的负载里尽力捞出应答字段。
    ///
    /// 命令被拒绝时（超长、非 UTF-8、控制对缺 `=`）也要能回错误，否则用 `i=`
    /// 寻址的客户端只能等超时。扫描长度按核心的控制段上限封顶。
    fn recover(payload: &[u8]) -> Self {
        let rest = payload.strip_prefix(b"G").unwrap_or(payload);
        let end = rest
            .iter()
            .take(protocol::MAX_CONTROL_BYTES)
            .position(|byte| *byte == b';')
            .unwrap_or_else(|| rest.len().min(protocol::MAX_CONTROL_BYTES));
        let Ok(control) = std::str::from_utf8(&rest[..end]) else {
            return Self::default();
        };
        let mut target = Self::default();
        for pair in control.split(',') {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            match key {
                "i" => target.image_id = value.parse().ok(),
                "I" => target.image_number = value.parse().ok(),
                "p" => target.placement_id = value.parse().ok(),
                "q" => {
                    if let Some(quiet) = value.parse::<u8>().ok().filter(|quiet| *quiet <= 2) {
                        target.quiet = quiet;
                        target.quiet_specified = true;
                    }
                }
                _ => {}
            }
        }
        target
    }

    /// 只有带 `i=` 或 `I=` 的命令才会被应答（kitty 的寻址规则）。
    fn addressed(&self) -> bool {
        self.image_id.is_some() || self.image_number.is_some()
    }

    fn fields(&self) -> Option<String> {
        if !self.addressed() {
            return None;
        }
        let mut fields = Vec::with_capacity(3);
        if let Some(id) = self.image_id {
            fields.push(format!("i={id}"));
        }
        if let Some(number) = self.image_number {
            fields.push(format!("I={number}"));
        }
        // p=0 是「无放置」的占位，回显它只会让客户端困惑。
        if let Some(placement) = self.placement_id.filter(|id| *id != 0) {
            fields.push(format!("p={placement}"));
        }
        Some(fields.join(","))
    }
}

/// `a=T` / `a=p` 带来的放置控制。核心不建模这些键，由本模块从控制对里读出。
struct PlacementRequest {
    placement_id: Option<u32>,
    col: u32,
    row: u32,
    buffer_row: usize,
    alternate_rows: Option<Box<[RawRowId]>>,
    cols: u32,
    rows: u32,
    src_x: u32,
    src_y: u32,
    src_width: Option<u32>,
    src_height: Option<u32>,
    z: i32,
}

#[cfg(test)]
impl std::fmt::Debug for PlacementRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut record = f.debug_struct("PlacementRequest");
        record
            .field("placement_id", &self.placement_id)
            .field("col", &self.col)
            .field("row", &self.row)
            .field("buffer_row", &self.buffer_row)
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .field("src_x", &self.src_x)
            .field("src_y", &self.src_y)
            .field("src_width", &self.src_width)
            .field("src_height", &self.src_height)
            .field("z", &self.z);
        if let Some(rows) = &self.alternate_rows {
            record.field("alternate_rows", rows);
        }
        record.finish()
    }
}

pub(crate) struct PlacementPosition<'a> {
    pub col: u32,
    pub row: u32,
    pub buffer_row: usize,
    /// The active alternate rows from the cursor through the grid's bottom.
    pub alternate_rows: Option<&'a [RawRowId]>,
}

impl PlacementRequest {
    fn from_command(
        command: &Command<'_>,
        position: &PlacementPosition<'_>,
    ) -> Result<Self, Failure> {
        let rows = command.u32_value("r")?.unwrap_or(1).max(1);
        Ok(Self {
            placement_id: command.placement.filter(|id| *id != 0),
            // 屏幕位置来自光标，不是 x=/y=。
            col: position.col,
            row: position.row,
            buffer_row: position.buffer_row,
            alternate_rows: position
                .alternate_rows
                .map(|ids| Box::from(ids.get(..rows as usize).unwrap_or_default())),
            cols: command.u32_value("c")?.unwrap_or(1).max(1),
            rows,
            src_x: command.u32_value("x")?.unwrap_or(0),
            src_y: command.u32_value("y")?.unwrap_or(0),
            // w=0 / h=0 在协议里就是「到边缘为止」。
            src_width: command.u32_value("w")?.filter(|width| *width != 0),
            src_height: command.u32_value("h")?.filter(|height| *height != 0),
            z: command.i32_value("z")?.unwrap_or(0),
        })
    }
}

// Client image IDs are scoped to a screen, while both screens share the
// terminal's image-cache and in-flight memory budgets.
type ImageKey = (u32, bool);

/// Kitty 图像协议状态管理
pub struct KittyGraphicsState {
    media: jterm_engine::terminal::InlineMediaStore,
    images: HashMap<ImageKey, KittyImage>,
    placements: Vec<KittyPlacement>,
    assembler: Assembler,
    /// 待发往 PTY 的协议应答。
    responses: Vec<u8>,
    /// 在途分块传输的 `a=T` 放置控制，按图像 id 记账。它们只出现在首块里，
    /// 核心不会携带，所以在这里记一份，等最后一块落地时消费。
    pending_placements: HashMap<u32, PlacementRequest>,
    /// 在途分块传输的收件人。续块只带 `m=`/`q=`，没有它就无法回复最后一块。
    chunked_target: Option<ResponseTarget>,
    next_generation: u64,
    total_decoded: u32,
    total_bytes_processed: u64,
    total_image_memory: u64,
    access_order: std::collections::VecDeque<ImageKey>,
}

impl KittyGraphicsState {
    pub fn new() -> Self {
        Self {
            images: HashMap::new(),
            placements: Vec::new(),
            assembler: Assembler::new(CAPS),
            media: Default::default(),
            responses: Vec::new(),
            pending_placements: HashMap::new(),
            chunked_target: None,
            next_generation: 1,
            total_decoded: 0,
            total_bytes_processed: 0,
            total_image_memory: 0,
            access_order: std::collections::VecDeque::new(),
        }
    }

    // Anonymous OSC images cannot be placed again. Drop the playback
    // owner when its final placement retires, preserving any frame readers.
    fn release_detached_media(&mut self) {
        if self.media.retained_bytes() == 0 {
            return;
        }
        let stale: Vec<_> = self
            .images
            .iter()
            .filter(|((id, alternate), image)| {
                image.playback.is_some()
                    && !self
                        .placements
                        .iter()
                        .any(|p| p.image_id == *id && p.is_on_screen(*alternate))
            })
            .map(|(&key, _)| key)
            .collect();
        for (id, alternate) in stale {
            self.remove_image(id, alternate);
        }
    }

    pub(crate) fn decode_media(
        &mut self,
        file: &[u8],
        cell: (u16, u16),
        viewport: (usize, usize),
        col: usize,
        allow_placement: bool,
    ) -> Option<jterm_engine::terminal::InlineMediaPlacement> {
        self.release_detached_media();
        self.media.decode_file(
            file,
            cell,
            viewport,
            col,
            // Continuation packets do not need a new placement. Route them
            // while a pending text wrap prevents opening another image.
            if allow_placement {
                jterm_core::inline_media::decode_extended
            } else {
                |_, _| None
            },
        )
    }

    pub(crate) fn place_media(
        &mut self,
        media: jterm_engine::terminal::InlineMediaPlacement,
        position: PlacementPosition<'_>,
    ) {
        let alternate = position.alternate_rows.is_some();
        let image_id = self.free_media_id(alternate);
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.images.insert(
            (image_id, alternate),
            KittyImage {
                generation,
                format: Format::Rgba8,
                width: media.raster.width(),
                height: media.raster.height(),
                data: Vec::new(),
                stream: media.raster.is_stream().then(Default::default),
                playback: Some(std::sync::Arc::new(
                    jterm_core::inline_media::Playback::new(media.raster),
                )),
            },
        );
        self.access_order.push_back((image_id, alternate));
        self.add_placement(
            image_id,
            PlacementRequest {
                placement_id: None,
                col: position.col,
                row: position.row,
                buffer_row: position.buffer_row,
                alternate_rows: position
                    .alternate_rows
                    .map(|rows| Box::from(&rows[..media.rows as usize])),
                cols: media.cols.into(),
                rows: media.rows.into(),
                src_x: 0,
                src_y: 0,
                src_width: None,
                src_height: None,
                z: 0,
            },
        );
        self.enforce_image_limits();
    }

    fn free_media_id(&self, alternate: bool) -> u32 {
        (1..=u32::MAX)
            .rev()
            .find(|id| !self.images.contains_key(&(*id, alternate)))
            .expect("bounded placement count leaves free storage ids")
    }

    // Anonymous OSC images must never be replaced by a client-chosen Kitty ID.
    fn relocate_media(&mut self, id: u32, alternate: bool) {
        let key = (id, alternate);
        if !self
            .images
            .get(&key)
            .is_some_and(|image| image.playback.is_some())
        {
            return;
        }
        let next = self.free_media_id(alternate);
        if let Some(image) = self.images.remove(&key) {
            self.images.insert((next, alternate), image);
            for item in &mut self.access_order {
                if *item == key {
                    *item = (next, alternate);
                }
            }
            for p in &mut self.placements {
                if p.image_id == id && p.is_on_screen(alternate) {
                    p.image_id = next;
                }
            }
        }
    }

    /// 取走待发往 PTY 的协议应答。
    pub fn take_responses(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.responses)
    }

    fn enforce_image_limits(&mut self) {
        while self.images.len() > MAX_KITTY_IMAGES
            || self.total_image_memory > MAX_KITTY_CACHE_MB * 1024 * 1024
        {
            if let Some((id, alternate)) = self.access_order.pop_front() {
                self.remove_image(id, alternate);
                self.placements
                    .retain(|p| p.image_id != id || !p.is_on_screen(alternate));
            } else {
                break;
            }
        }
    }

    fn remove_image(&mut self, id: u32, alternate: bool) {
        let key = (id, alternate);
        if let Some(image) = self.images.remove(&key) {
            self.total_image_memory = self
                .total_image_memory
                .saturating_sub(image.data.len() as u64);
        }
        self.access_order.retain(|&entry| entry != key);
    }

    /// 处理一个 APC-G 负载（`ESC _` 与 `ESC \` 之间的字节），光标位于原点。
    #[cfg(test)]
    pub fn parse_graphics_payload(&mut self, payload: &[u8]) -> Result<(), String> {
        self.parse_graphics_payload_at(payload, 0, 0)
    }

    /// 处理一个 APC-G 负载；`cursor_col`/`cursor_row` 是命令抵达时的光标格，
    /// `a=T` 与 `a=p` 的放置以它为左上角。
    ///
    /// 失败时会（在客户端允许的前提下）排入一条错误应答，然后把同一段文本作为
    /// `Err` 返回给调用方记日志。
    #[cfg(test)]
    pub fn parse_graphics_payload_at(
        &mut self,
        payload: &[u8],
        cursor_col: u32,
        cursor_row: u32,
    ) -> Result<(), String> {
        self.parse_graphics_payload_at_position(
            payload,
            PlacementPosition {
                col: cursor_col,
                row: cursor_row,
                buffer_row: cursor_row as usize,
                alternate_rows: None,
            },
        )
    }

    /// Terminal-owned entry point that records both the grid row needed by
    /// today's renderer and the absolute buffer row needed by block clearing,
    /// scrollback trimming and width normalization.
    pub(crate) fn parse_graphics_payload_at_position(
        &mut self,
        payload: &[u8],
        position: PlacementPosition<'_>,
    ) -> Result<(), String> {
        let result = match self.dispatch(payload, &position) {
            Ok(Reply::Silent) => Ok(()),
            Ok(Reply::Ok(target)) => {
                self.answer(target, None);
                Ok(())
            }
            Err(failure) => {
                // 续块自己不带 i=，失败时得借在途传输的身份来回话。
                let target = self.recover_target(payload);
                self.answer(target, Some(&failure));
                Err(failure.message)
            }
        };
        // 没有任何在途传输了，首块记下的那份状态也就无人认领。
        if !self.assembler.has_pending() {
            self.pending_placements.clear();
            self.chunked_target = None;
        }
        result
    }

    fn dispatch(
        &mut self,
        payload: &[u8],
        position: &PlacementPosition<'_>,
    ) -> Result<Reply, Failure> {
        if !protocol::is_graphics_payload(payload) {
            return Ok(Reply::Silent);
        }
        let alternate = position.alternate_rows.is_some();
        // 首块携带的放置控制和收件人核心都不保留，先自己读一遍。控制段很短，
        // 这次解析相对 base64 解码可以忽略不计；解析失败留给 feed 去报错。
        let mut direct_placement = None;
        if let Ok(command) = protocol::parse_command(payload, &CAPS) {
            if command.action.is_transmit() && !command.is_continuation() {
                let request = match command.action {
                    Action::Display => Some(PlacementRequest::from_command(&command, position)?),
                    _ => None,
                };
                if command.more {
                    self.chunked_target = Some(ResponseTarget::from_command(&command));
                    if let (Some(request), Some(id)) = (request, command.id) {
                        if self.pending_placements.len() >= MAX_CHUNKED_PLACEMENTS
                            && !self.pending_placements.contains_key(&id)
                        {
                            return Err(Failure::invalid(
                                "too many concurrent chunked kitty transfers",
                            ));
                        }
                        self.pending_placements.insert(id, request);
                    }
                } else {
                    direct_placement = request;
                }
            }
        }

        match self.assembler.feed(payload)? {
            Step::NotOurs => Ok(Reply::Silent),
            Step::NeedMore => Ok(Reply::Silent),
            Step::Ready(assembled) => {
                let target = ResponseTarget::from_assembled(&assembled);
                self.store(assembled, direct_placement, alternate)?;
                Ok(Reply::Ok(target))
            }
            Step::Other {
                command,
                interrupted,
            } => {
                let target = ResponseTarget::from_command(&command);
                // 删除本来就可以打断传输；其它动作打断了就是客户端的错。
                if interrupted && command.action != Action::Delete {
                    return Err(Failure::invalid(
                        "chunked kitty transfer interrupted by another action",
                    ));
                }
                match command.action {
                    Action::Query => {
                        // t=f/t=t/t=s 在这里也要报不支持，否则 a=q 探测会误以为
                        // 本终端支持文件传输。
                        command.require_direct_transport()?;
                        Ok(Reply::Ok(target))
                    }
                    Action::Placement => {
                        self.handle_placement(&command, position)?;
                        Ok(Reply::Ok(target))
                    }
                    Action::Delete => {
                        self.handle_delete(&command, alternate)?;
                        Ok(Reply::Ok(target))
                    }
                    _ => Err(Failure::new("ENOTSUP", "unsupported kitty graphics action")),
                }
            }
        }
    }

    /// 把一次完成的传输解码成 RGBA 并入库。
    ///
    /// `direct` 是单块 `a=T` 当场读出的放置控制；分块传输的那份在首块就存进了
    /// `pending_placements`。
    fn store(
        &mut self,
        assembled: Assembled,
        direct: Option<PlacementRequest>,
        alternate: bool,
    ) -> Result<(), Failure> {
        let image_id = assembled
            .id
            .ok_or_else(|| Failure::invalid("kitty transfer without an image id (i=)"))?;
        let format = assembled.format;
        let display = assembled.display;
        // 无论这次是不是 a=T 都取走记账，免得半途中断的传输把放置留给下一张同 id 的图。
        let pending = self.pending_placements.remove(&image_id);
        let placement = direct.or(pending);
        let (data, width, height) = match format {
            // 核心已经按 IHDR 校验过尺寸，解码器不会被一个 100 字节的负载
            // 骗去分配一整块画布。
            Format::Png => Self::decode_png(assembled.bytes)?,
            Format::Rgb8 | Format::Rgba8 => assembled.into_rgba8()?,
        };

        let data_size = data.len() as u64;
        self.total_decoded += 1;
        self.total_bytes_processed += data_size;
        // Re-transmitting an existing id replaces the old image: drop its
        // memory and its stale access-order entry so the counter doesn't
        // drift (and later underflow in enforce_image_limits).
        self.relocate_media(image_id, alternate);
        self.remove_image(image_id, alternate);
        // A successful retransmission starts a new image lifecycle. Old
        // placements must not silently display unrelated replacement pixels.
        // Decode completed above, so a failed transfer preserves the old image.
        self.placements.retain(|placement| {
            placement.image_id != image_id || !placement.is_on_screen(alternate)
        });
        self.total_image_memory += data_size;
        self.access_order.push_back((image_id, alternate));

        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.images.insert(
            (image_id, alternate),
            KittyImage {
                stream: None,
                playback: None,
                generation,
                format,
                width,
                height,
                data,
            },
        );

        self.enforce_image_limits();

        if display {
            if let Some(request) = placement {
                self.add_placement(image_id, request);
            }
        }

        log::info!(
            "[KITTY_GRAPHICS] Stored image {} ({}x{}) format: {:?} | Stats: {} images, {}MB total",
            image_id,
            width,
            height,
            format,
            self.images.len(),
            self.total_bytes_processed / 1_000_000
        );
        Ok(())
    }

    /// 解码 `f=100`（PNG），返回 (RGBA 数据, 宽, 高)。
    fn decode_png(data: Vec<u8>) -> Result<(Vec<u8>, u32, u32), Failure> {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(data));
        // 核心已经确认过 PNG 签名，这里不再让解码器去猜格式。
        reader.set_format(image::ImageFormat::Png);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(CAPS.max_dimension);
        limits.max_image_height = Some(CAPS.max_dimension);
        limits.max_alloc = Some(CAPS.max_decoded_bytes as u64);
        reader.limits(limits);
        let decoded = reader
            .decode()
            .map_err(|error| Failure::invalid(format!("failed to decode PNG: {error}")))?;
        let (width, height) = (decoded.width(), decoded.height());
        let rgba = decoded.to_rgba8();
        log::debug!(
            "[KITTY_GRAPHICS] Decoded PNG {}x{} -> RGBA {}B",
            width,
            height,
            rgba.len()
        );
        Ok((rgba.into_raw(), width, height))
    }

    /// 处理放置操作 (a=p)
    fn handle_placement(
        &mut self,
        command: &Command<'_>,
        position: &PlacementPosition<'_>,
    ) -> Result<(), Failure> {
        let image_id = command
            .id
            .ok_or_else(|| Failure::invalid("kitty a=p without an image id (i=)"))?;
        if self
            .get_image_on(image_id, position.alternate_rows.is_some())
            .is_none_or(|image| image.playback.is_some())
        {
            return Err(Failure::missing(format!(
                "kitty image {image_id} does not exist"
            )));
        }
        let request = PlacementRequest::from_command(command, position)?;
        self.add_placement(image_id, request);
        Ok(())
    }

    fn add_placement(&mut self, image_id: u32, placement: PlacementRequest) {
        // The protocol identity is (image id, nonzero placement id). Reusing
        // that pair moves/replaces it. Anonymous placements remain anonymous:
        // inventing ids for them collides with later client-supplied ids.
        let placement_id = placement
            .placement_id
            .filter(|id| *id != 0 && image_id != 0);
        if let Some(id) = placement_id {
            let alternate = placement.alternate_rows.is_some();
            self.placements.retain(|existing| {
                existing.image_id != image_id
                    || existing.placement_id != Some(id)
                    || !existing.is_on_screen(alternate)
            });
        }

        self.placements.push(KittyPlacement {
            image_id,
            placement_id,
            col: placement.col,
            row: placement.row,
            buffer_row: placement.buffer_row,
            alternate_rows: placement.alternate_rows,
            cols: placement.cols,
            rows: placement.rows,
            src_x: placement.src_x,
            src_y: placement.src_y,
            src_width: placement.src_width,
            src_height: placement.src_height,
            z_index: placement.z,
        });

        if self.placements.len() > MAX_KITTY_PLACEMENTS {
            let excess = self.placements.len() - MAX_KITTY_PLACEMENTS;
            self.placements.drain(0..excess);
            self.release_detached_media();
        }

        // 按 z-order 排序
        self.placements.sort_by_key(|p| p.z_index);

        log::info!(
            "[KITTY_GRAPHICS] Placed image {} at cell ({},{}) span {}x{} crop ({},{}) z={}",
            image_id,
            placement.col,
            placement.row,
            placement.cols,
            placement.rows,
            placement.src_x,
            placement.src_y,
            placement.z
        );
    }

    /// 处理删除操作 (a=d)
    fn handle_delete(&mut self, command: &Command<'_>, alternate: bool) -> Result<(), Failure> {
        if command
            .id
            .and_then(|id| self.get_image_on(id, alternate))
            .is_some_and(|image| image.playback.is_some())
        {
            return Ok(());
        }
        if let Some(selector) = command.get("d") {
            // Explicit image deletion follows the Kitty lowercase/uppercase
            // distinction and never expands a placement-specific request to
            // every placement of that image.
            if !matches!(selector, "i" | "I") {
                return Err(Failure::new(
                    "ENOTSUP",
                    "unsupported kitty deletion selector",
                ));
            }
            let image_id = command.id.filter(|id| *id != 0).ok_or_else(|| {
                Failure::invalid("kitty image deletion requires a nonzero image id (i=)")
            })?;
            let placement_id = command.placement.filter(|id| *id != 0);
            self.placements.retain(|placement| {
                placement.image_id != image_id
                    || !placement.is_on_screen(alternate)
                    || placement_id.is_some_and(|id| placement.placement_id != Some(id))
            });
            if selector == "I" {
                self.prune_unreferenced_images(
                    &std::collections::HashSet::from([image_id]),
                    alternate,
                );
            }
            return Ok(());
        }
        // Preserve Frost's original selector-less, explicitly addressed delete
        // shorthand. New callers should use d=i or d=I for protocol semantics.
        if let Some(image_id) = command.id {
            self.remove_image(image_id, alternate);
            self.placements
                .retain(|p| p.image_id != image_id || !p.is_on_screen(alternate));
            log::info!("[KITTY_GRAPHICS] Deleted image {}", image_id);
        } else if let Some(placement_id) = command.placement {
            self.placements
                .retain(|p| p.placement_id != Some(placement_id) || !p.is_on_screen(alternate));
            log::info!("[KITTY_GRAPHICS] Deleted placement {}", placement_id);
        } else {
            return Err(Failure::invalid(
                "kitty a=d without an image id (i=) or placement id (p=)",
            ));
        }

        Ok(())
    }

    /// 借在途传输的身份补齐一个续块的收件人。
    fn recover_target(&self, payload: &[u8]) -> ResponseTarget {
        let recovered = ResponseTarget::recover(payload);
        if recovered.addressed() {
            return recovered;
        }
        match self.chunked_target {
            Some(chunked) if recovered.quiet_specified => ResponseTarget {
                quiet: recovered.quiet,
                quiet_specified: true,
                ..chunked
            },
            Some(chunked) => chunked,
            None => recovered,
        }
    }

    /// Abort pending transfer state without reflecting untrusted parser input.
    /// Completed images remain available; only the in-flight assembly is lost.
    pub(crate) fn abort_pending_transfer(&mut self) {
        self.assembler.reset();
        self.pending_placements.clear();
        self.chunked_target = None;
    }

    /// 拒绝一个到不了控制解析器的 APC-G（例如超出解析器上限的包），同时仍按
    /// 可恢复的身份与安静级别应答：`i=` 寻址的客户端看到 EINVAL 而不是干等
    /// 超时。在途分块随之作废——被拒绝的传输不允许之后再拼出一张图。
    pub(crate) fn reject_graphics_payload(&mut self, payload: &[u8], error: &str) {
        let target = self.recover_target(payload);
        self.abort_pending_transfer();
        self.answer(target, Some(&Failure::invalid(error)));
    }

    /// 排入一条协议应答。只回复带 `i=`/`I=` 的命令；`q=1` 吃掉 `OK`，
    /// `q=2` 连错误一起吃掉。
    fn answer(&mut self, target: ResponseTarget, failure: Option<&Failure>) {
        let Some(fields) = target.fields() else {
            return;
        };
        let body = match failure {
            None if target.quiet >= 1 => return,
            None => "OK".to_string(),
            Some(_) if target.quiet >= 2 => return,
            Some(failure) => {
                let message = bound_protocol_message(&failure.message);
                if message.contains('\u{fffd}')
                    || jterm_core::review_input::contains_visual_spoofing(&message)
                {
                    failure.code.to_string()
                } else {
                    format!("{}:{message}", failure.code)
                }
            }
        };
        let response = format!("\x1b_G{fields};{body}\x1b\\");
        if self.responses.len().saturating_add(response.len()) <= MAX_PENDING_RESPONSE_BYTES {
            self.responses.extend_from_slice(response.as_bytes());
        } else {
            log::warn!(
                "[KITTY_GRAPHICS] Dropping protocol response: pending buffer reached {} bytes",
                MAX_PENDING_RESPONSE_BYTES
            );
        }
    }

    /// 获取性能统计
    #[allow(dead_code)]
    pub fn get_stats(&self) -> (u32, u64, usize) {
        (
            self.total_decoded,
            self.total_bytes_processed,
            self.images.len(),
        )
    }

    /// 获取所有放置
    #[cfg(test)]
    pub fn get_placements(&self) -> &[KittyPlacement] {
        &self.placements
    }

    pub fn placements_on(
        &self,
        alternate: bool,
    ) -> impl DoubleEndedIterator<Item = &KittyPlacement> {
        self.placements
            .iter()
            .filter(move |p| p.is_on_screen(alternate))
    }

    pub fn clear_alternate(&mut self) {
        self.reset_transfers();
        self.placements.retain(|p| p.is_on_screen(false));
        let retired: Vec<_> = self
            .images
            .keys()
            .filter_map(|&(id, alt)| alt.then_some(id))
            .collect();
        for id in retired {
            self.remove_image(id, true);
        }
    }

    /// A clipped placement can't regain its original rows later. A transfer
    /// with a clipped first-chunk anchor may still finish storing its pixels.
    pub fn retain_alternate_anchors(&mut self, rows: &[RawRowId]) {
        let before = self.placements.len();
        let retained = |anchor: Option<&[RawRowId]>| {
            anchor.is_none_or(|ids| alternate_anchor_row(rows, ids).is_some())
        };
        self.placements.retain(|p| retained(p.alternate_rows()));
        self.pending_placements
            .retain(|_, p| retained(p.alternate_rows.as_deref()));
        if self.placements.len() != before {
            self.release_detached_media();
        }
    }

    // Frost can retain synchronized alternate text before the hidden primary
    // grid. The insertion moves primary live anchors without moving history.
    pub fn on_alternate_history_appended(&mut self, history: usize) {
        let before = self.placements.len();
        self.placements.retain_mut(|placement| {
            if !placement.is_on_screen(false) {
                return true;
            }
            if placement.buffer_row >= history {
                placement.buffer_row = placement.buffer_row.saturating_add(1);
                return true;
            }
            placement.buffer_row.saturating_add(placement.rows as usize) <= history
        });
        if self.placements.len() != before {
            self.release_detached_media();
        }
    }

    /// Select unique crop textures before allocating pixel copies.
    /// The decoded-image budget does not bound this cache: many placements can
    /// crop the same image differently. Highest-z/latest placements win when
    /// the byte budget fills; source images and placements remain untouched.
    pub fn render_crops(
        &self,
        remaining: &mut usize,
        alternate_rows: Option<&[RawRowId]>,
    ) -> Vec<(u32, Crop)> {
        let alternate = alternate_rows.is_some();
        let mut seen = std::collections::HashSet::new();
        let mut crops = Vec::new();
        for placement in self.placements_on(alternate).rev() {
            if let (Some(grid), Some(anchor)) = (alternate_rows, placement.alternate_rows()) {
                let Some(row) = alternate_anchor_row(grid, anchor) else {
                    continue;
                };
                if placement.rows as usize > grid.len() - row {
                    continue;
                }
            }
            let Some(image) = self.get_image_on(placement.image_id, alternate) else {
                continue;
            };
            let Some(crop) = placement_crop(image, placement) else {
                continue;
            };
            let key = (placement.image_id, crop);
            if !seen.insert(key) {
                continue;
            }
            let Some(bytes) = (crop.2 as usize)
                .checked_mul(crop.3 as usize)
                .and_then(|pixels| pixels.checked_mul(4))
            else {
                continue;
            };
            if bytes > *remaining {
                continue;
            }
            *remaining -= bytes;
            crops.push(key);
        }
        crops
    }

    fn prune_unreferenced_images(
        &mut self,
        candidates: &std::collections::HashSet<u32>,
        alternate: bool,
    ) {
        for &image_id in candidates {
            if self
                .placements_on(alternate)
                .any(|placement| placement.image_id == image_id)
                || self
                    .pending_placements
                    .get(&image_id)
                    .is_some_and(|p| p.alternate_rows.is_some() == alternate)
            {
                continue;
            }
            self.remove_image(image_id, alternate);
        }
    }

    /// Remove placements belonging to finalized history while preserving any
    /// placement anchored at or after the current live OSC 133 lifecycle.
    /// `None` means there is no live lifecycle, so every placement is history.
    /// Images that became orphaned solely because of this removal are released.
    pub fn retain_placements_from_buffer_row(&mut self, live_start: Option<usize>) -> usize {
        let mut removed_images = std::collections::HashSet::new();
        let before = self.placements.len();
        self.placements.retain(|placement| {
            let keep = !placement.is_on_screen(false)
                || live_start.is_some_and(|start| placement.buffer_row >= start);
            if !keep {
                removed_images.insert(placement.image_id);
            }
            keep
        });
        self.prune_unreferenced_images(&removed_images, false);
        before - self.placements.len()
    }

    /// Inverse of [`Self::retain_placements_from_buffer_row`] for undo-clear,
    /// called after `inserted_rows` rows came back at the buffer front:
    /// surviving anchors shift up to stay on their text, then the stashed
    /// placements return with their original absolute rows. An image id still
    /// referenced keeps its current data; only absent images are re-admitted
    /// (and re-accounted against the memory budget).
    pub fn restore_cleared_placements(
        &mut self,
        inserted_rows: usize,
        mut placements: Vec<KittyPlacement>,
        images: Vec<(u32, KittyImage)>,
    ) {
        if inserted_rows > 0 {
            for placement in self.placements.iter_mut().filter(|p| p.is_on_screen(false)) {
                placement.buffer_row = placement.buffer_row.saturating_add(inserted_rows);
            }
            for request in self
                .pending_placements
                .values_mut()
                .filter(|p| p.alternate_rows.is_none())
            {
                request.buffer_row = request.buffer_row.saturating_add(inserted_rows);
            }
        }
        // OSC images are anonymous. An active placement may already have
        // reused a private id while the corresponding history was stashed.
        // Remap the restored image without retargeting either placement.
        let reserved: std::collections::HashSet<_> = images.iter().map(|(id, _)| *id).collect();
        for (mut image_id, image) in images {
            if self.images.contains_key(&(image_id, false)) {
                if image.playback.is_some() {
                    let replacement = (1..=u32::MAX)
                        .rev()
                        .find(|id| {
                            !reserved.contains(id) && !self.images.contains_key(&(*id, false))
                        })
                        .expect("bounded image count leaves free storage ids");
                    for p in placements.iter_mut().filter(|p| p.image_id == image_id) {
                        p.image_id = replacement;
                    }
                    image_id = replacement;
                } else {
                    self.relocate_media(image_id, false);
                    if self.images.contains_key(&(image_id, false)) {
                        continue;
                    }
                }
            }
            self.total_image_memory = self
                .total_image_memory
                .saturating_add(image.data.len() as u64);
            self.access_order.push_back((image_id, false));
            self.images.insert((image_id, false), image);
        }
        // The stash predates the survivors; keeping it ahead of them preserves
        // arrival paint order for equal z-indexes under the stable re-sort.
        let mut combined = placements;
        combined.append(&mut self.placements);
        // New output can fill the normal placement budget while this history
        // is stashed. Undo must not accumulate another full budget on every
        // clear/restore cycle; evict the oldest restored prefix first.
        if combined.len() > MAX_KITTY_PLACEMENTS {
            combined.drain(..combined.len() - MAX_KITTY_PLACEMENTS);
        }
        self.placements = combined;
        self.placements.sort_by_key(|placement| placement.z_index);
        self.enforce_image_limits();
    }

    /// Keep placement buffer anchors aligned when physical rows fall off the
    /// top of scrollback. Placements whose own anchor disappeared are removed;
    /// surviving grid/history placements shift with the text.
    pub fn on_buffer_rows_trimmed(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        let mut removed_images = std::collections::HashSet::new();
        self.placements.retain_mut(|placement| {
            if !placement.is_on_screen(false) {
                return true;
            }
            if placement.buffer_row < count {
                removed_images.insert(placement.image_id);
                false
            } else {
                placement.buffer_row -= count;
                true
            }
        });
        for request in self
            .pending_placements
            .values_mut()
            .filter(|p| p.alternate_rows.is_none())
        {
            request.buffer_row = request.buffer_row.saturating_sub(count);
        }
        self.prune_unreferenced_images(&removed_images, false);
    }

    /// Rebase placements that remained in the unchanged grid after scrollback
    /// width reflow. Placements inside the reflowed prefix have no trustworthy
    /// physical-row mapping and are discarded with the corresponding block row
    /// anchors; their unreferenced image data is released.
    pub fn on_scrollback_reflow(&mut self, old_rows: usize, new_rows: usize) {
        let mut removed_images = std::collections::HashSet::new();
        self.placements.retain_mut(|placement| {
            if !placement.is_on_screen(false) {
                return true;
            }
            if placement.buffer_row < old_rows {
                removed_images.insert(placement.image_id);
                false
            } else {
                placement.buffer_row =
                    new_rows.saturating_add(placement.buffer_row.saturating_sub(old_rows));
                true
            }
        });
        for request in self
            .pending_placements
            .values_mut()
            .filter(|p| p.alternate_rows.is_none())
        {
            request.buffer_row = if request.buffer_row < old_rows {
                0
            } else {
                new_rows.saturating_add(request.buffer_row - old_rows)
            };
        }
        self.prune_unreferenced_images(&removed_images, false);
    }

    /// 获取图像
    pub fn get_image(&self, id: u32) -> Option<&KittyImage> {
        self.get_image_on(id, false)
    }

    pub fn get_image_on(&self, id: u32, alternate: bool) -> Option<&KittyImage> {
        self.images.get(&(id, alternate))
    }

    pub fn image_count(&self) -> usize {
        self.images.len()
    }

    pub fn image_memory_mb(&self) -> u64 {
        self.total_image_memory
            .saturating_add(self.media.retained_bytes() as u64)
            / 1_000_000
    }

    /// 丢弃所有在途分块传输与未取走的应答。
    ///
    /// 这里没有时钟：半截上传的兜底是终端复位（RIS）加上核心的在途字节总量
    /// 上限，而不是一个挂钟超时。
    pub fn reset_transfers(&mut self) {
        self.assembler.reset();
        self.pending_placements.clear();
        self.chunked_target = None;
        self.responses.clear();
    }

    /// 清除所有数据
    pub fn clear(&mut self) {
        self.images.clear();
        self.placements.clear();
        self.reset_transfers();
        self.total_decoded = 0;
        self.total_bytes_processed = 0;
        self.total_image_memory = 0;
        self.access_order.clear();
    }
}

impl Default for KittyGraphicsState {
    fn default() -> Self {
        Self::new()
    }
}

// TITLE_ORACLE_TEST_HELPER_BEGIN
// DRAFT append to src/kitty_graphics.rs under cfg(test), after source lock review.
// No mutation, drain, decode, elapsed-time call, or hashing.
#[cfg(test)]
struct LegacyPlacement<'a>(&'a KittyPlacement);

#[cfg(test)]
impl std::fmt::Debug for LegacyPlacement<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let p = self.0;
        f.debug_struct("KittyPlacement")
            .field("image_id", &p.image_id)
            .field("placement_id", &p.placement_id)
            .field("col", &p.col)
            .field("row", &p.row)
            .field("buffer_row", &p.buffer_row)
            .field("cols", &p.cols)
            .field("rows", &p.rows)
            .field("src_x", &p.src_x)
            .field("src_y", &p.src_y)
            .field("src_width", &p.src_width)
            .field("src_height", &p.src_height)
            .field("z_index", &p.z_index)
            .finish()
    }
}

#[cfg(test)]
struct LegacyPlacementRequest<'a>(&'a PlacementRequest);

#[cfg(test)]
impl std::fmt::Debug for LegacyPlacementRequest<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let p = self.0;
        f.debug_struct("PlacementRequest")
            .field("placement_id", &p.placement_id)
            .field("col", &p.col)
            .field("row", &p.row)
            .field("buffer_row", &p.buffer_row)
            .field("cols", &p.cols)
            .field("rows", &p.rows)
            .field("src_x", &p.src_x)
            .field("src_y", &p.src_y)
            .field("src_width", &p.src_width)
            .field("src_height", &p.src_height)
            .field("z", &p.z)
            .finish()
    }
}

#[cfg(test)]
pub(crate) fn title_oracle_placements(placements: &[KittyPlacement]) -> String {
    format!(
        "{:?}",
        placements.iter().map(LegacyPlacement).collect::<Vec<_>>()
    )
}

#[cfg(test)]
impl KittyGraphicsState {
    /// Additional typed ownership control, not a replacement for the complete
    /// assembler/placement/response-target lanes in the sealed observer.
    pub(crate) fn oracle_pending_transfer_state(
        &self,
    ) -> (bool, usize, Vec<(u32, bool)>, Option<u32>) {
        let mut placements: Vec<_> = self
            .pending_placements
            .iter()
            .map(|(id, request)| (*id, request.alternate_rows.is_some()))
            .collect();
        placements.sort_unstable();
        (
            self.assembler.has_pending(),
            self.assembler.pending_bytes(),
            placements,
            self.chunked_target.and_then(|target| target.image_id),
        )
    }

    pub(crate) fn title_oracle_images_for_placements(
        &self,
        placements: &[KittyPlacement],
    ) -> Vec<(u32, KittyImage)> {
        // The archived placement, not the terminal's current screen, owns each
        // payload. Preserve distinct same-number images from both screens.
        let owners: std::collections::BTreeSet<_> = placements
            .iter()
            .map(|p| (p.image_id, p.is_on_screen(true)))
            .collect();
        owners
            .into_iter()
            .filter_map(|(id, alternate)| {
                self.get_image_on(id, alternate)
                    .map(|image| (id, image.clone()))
            })
            .collect()
    }

    pub(crate) fn title_oracle_legacy_snapshot(
        &self,
        alternate_grid: &[RawRowId],
    ) -> serde_json::Value {
        // The sealed seeds contain both screens. The original image map had
        // one ID domain; fail rather than collapse two current images with
        // the same ID into one legacy observation.
        let mut images = self
            .images
            .iter()
            .map(|((id, _), image)| (id, image))
            .collect::<Vec<_>>();
        images.sort_by_key(|(id, _)| **id);
        assert!(
            images.windows(2).all(|pair| pair[0].0 != pair[1].0),
            "legacy oracle requires unambiguous image IDs"
        );
        for placement in &self.placements {
            assert!(
                self.get_image_on(placement.image_id, placement.is_on_screen(true))
                    .is_some(),
                "every observed placement retains its screen-owned pixels"
            );
            if let Some(anchor) = placement.alternate_rows() {
                assert!(!anchor.is_empty());
                assert_eq!(
                    alternate_anchor_row(alternate_grid, anchor),
                    Some(placement.row as usize),
                    "alternate image row anchors must resolve to their rendered row"
                );
            }
        }
        for request in self.pending_placements.values() {
            if let Some(anchor) = &request.alternate_rows {
                assert!(!anchor.is_empty());
                assert_eq!(
                    alternate_anchor_row(alternate_grid, anchor),
                    Some(request.row as usize),
                    "pending image anchors must resolve to their requested row"
                );
            }
        }
        let mut pending = self
            .pending_placements
            .iter()
            .map(|(id, p)| (id, LegacyPlacementRequest(p)))
            .collect::<Vec<_>>();
        pending.sort_by_key(|(id, _)| **id);
        let mut snapshot = self.title_oracle_snapshot(false);
        snapshot["images"] = format!("{images:?}").into();
        snapshot["placements"] = title_oracle_placements(&self.placements).into();
        snapshot["pending_placements"] = format!("{pending:?}").into();
        snapshot["access_order"] = serde_json::json!(self
            .access_order
            .iter()
            .map(|&(id, _)| id)
            .collect::<Vec<_>>());
        snapshot
    }

    pub(crate) fn title_oracle_snapshot(&self, alternate: bool) -> serde_json::Value {
        // Observe the actual owning screen; odd corpus seeds upload on alternate.
        let mut images = self
            .images
            .iter()
            .filter_map(|((id, alt), image)| (*alt == alternate).then_some((id, image)))
            .collect::<Vec<_>>();
        images.sort_by_key(|(id, _)| **id);
        let mut pending = self.pending_placements.iter().collect::<Vec<_>>();
        pending.sort_by_key(|(id, _)| **id);
        // Assembler Debug is complete but contains an internal HashMap. Seeds
        // admit at most ONE pending id and title-only corpus admits no APC;
        // therefore order is deterministic in this lane. If the corpus expands
        // to multiple in-flight images this MUST be replaced by a typed sorted
        // snapshot in the shared protocol, not a fingerprint or regex rewrite.
        let assembler = format!("{:?}", self.assembler);
        // Inspected Pending's Debug contains only typed numbers/enums/Vec<u8>.
        // Count structural nodes, never rewrite content. Full source is sealed.
        let pending_nodes = assembler.matches("Pending {").count();
        assert!(
            pending_nodes <= 1,
            "single in-flight identity required for deterministic Debug map order"
        );
        assert_eq!(pending_nodes > 0, self.assembler.has_pending());
        assert!(pending.len() <= 1);
        if pending_nodes == 1 {
            assert_eq!(self.assembler.pending_bytes(), 4);
        }
        serde_json::json!({
            "images":format!("{images:?}"),
            "placements":format!("{:?}",self.placements),
            "assembler":assembler,
            "responses":self.responses,
            "pending_placements":format!("{pending:?}"),
            "chunked_target":format!("{:?}",self.chunked_target),
            "next_generation":self.next_generation,
            "total_decoded":self.total_decoded,
            "total_bytes_processed":self.total_bytes_processed,
            "total_image_memory":self.total_image_memory,
            "access_order":self.access_order.iter().filter_map(|&(id, alt)| (alt == alternate).then_some(id)).collect::<Vec<_>>(),
        })
    }
}

// TITLE_ORACLE_TEST_HELPER_END
#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn encode(data: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(data)
    }

    /// `[1, 2, 3, 4]` split the way a real client chunks a transfer: at a
    /// base64 boundary, not at a byte boundary (`AQI=` + `AwQ=` would put
    /// padding in the middle of the stream).
    const CHUNK_HEAD: &str = "AQID";
    const CHUNK_TAIL: &str = "BA==";

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba([9, 8, 7, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("encode png");
        out.into_inner()
    }

    fn responses(state: &mut KittyGraphicsState) -> String {
        String::from_utf8(state.take_responses()).expect("responses are UTF-8")
    }

    #[test]
    fn codex_sidebar_reuses_an_id_across_uploads_moves_and_close() {
        let mut graphics = KittyGraphicsState::new();
        let id = 49408;
        graphics
            .parse_graphics_payload(b"Ga=T,f=32,s=1,v=1,i=49408,q=2;AQIDBA==")
            .unwrap();
        let rows: Vec<_> = (1..=42).map(RawRowId::new).collect();
        let send = |state: &mut KittyGraphicsState, col: u32, payload: &str| {
            state
                .parse_graphics_payload_at_position(
                    payload.as_bytes(),
                    PlacementPosition {
                        col,
                        row: 14,
                        buffer_row: 14,
                        alternate_rows: Some(&rows[14..]),
                    },
                )
                .unwrap();
        };
        // Codex uses one alternate-screen id even for different preview tabs.
        let png = encode(&png_bytes(300, 200));
        let (head, tail) = png.split_at(64);
        send(
            &mut graphics,
            79,
            &format!("Ga=T,t=d,f=100,c=37,r=13,q=2,i=49408,m=1,C=1;{head}"),
        );
        assert!(graphics.placements_on(true).next().is_none());
        send(&mut graphics, 80, &format!("Gm=0;{tail}"));
        let initial = graphics.get_image_on(id, true).unwrap().generation;
        assert_eq!(graphics.placements_on(true).next().unwrap().col, 79);
        // A position-only update preserves the uploaded pixels.
        send(&mut graphics, 40, "Ga=d,d=i,i=49408,q=2;");
        assert!(graphics.placements_on(true).next().is_none());
        send(&mut graphics, 40, "Ga=p,i=49408,c=38,r=13,C=1,q=2;");
        assert_eq!(graphics.get_image_on(id, true).unwrap().generation, initial);
        assert_eq!(graphics.placements_on(true).next().unwrap().cols, 38);
        send(&mut graphics, 40, "Ga=d,d=I,i=49408,q=2;");
        assert!(graphics.get_image_on(id, true).is_none());
        send(
            &mut graphics,
            40,
            &format!("Ga=T,t=d,f=100,c=38,r=13,q=2,i=49408,m=0,C=1;{png}"),
        );
        assert_ne!(graphics.get_image_on(id, true).unwrap().generation, initial);
        assert_eq!(graphics.placements_on(true).count(), 1);
        assert!(graphics.take_responses().is_empty());
        graphics.clear_alternate();
        assert!(graphics.get_image_on(id, true).is_none());
        assert!(graphics.placements_on(true).next().is_none());
        assert_eq!(graphics.get_image(id).unwrap().data, [1, 2, 3, 4]);
        assert_eq!(graphics.placements_on(false).count(), 1);
    }

    #[test]
    fn crop_texture_budget_bounds_fanout_without_mutating_protocol_state() {
        let mut state = KittyGraphicsState::new();
        let data = vec![255; 64 * 64 * 4];
        state
            .parse_graphics_payload(format!("Gf=32,s=64,v=64,a=t,i=1;{}", encode(&data)).as_bytes())
            .unwrap();
        for x in 0..64 {
            state
                .parse_graphics_payload(format!("Ga=p,i=1,p={},x={x};", x + 1).as_bytes())
                .unwrap();
        }
        let old_bytes: usize = state
            .get_placements()
            .iter()
            .map(|placement| {
                let crop = placement_crop(state.get_image(1).unwrap(), placement).unwrap();
                crop.2 as usize * crop.3 as usize * 4
            })
            .sum();
        assert_eq!(old_bytes, 532_480, "one 16 KiB source amplified 32.5 times");
        let budget = 32 * 1024;
        let mut remaining = budget;
        let crops = state.render_crops(&mut remaining, None);
        let bytes: usize = crops
            .iter()
            .map(|(_, crop)| crop.2 as usize * crop.3 as usize * 4)
            .sum();
        assert!(bytes <= budget);
        assert_eq!(budget - bytes, remaining);
        assert!(crops.len() < 64);
        assert_eq!(crops.first().unwrap().1 .0, 63, "latest topmost crop wins");
        assert_eq!(state.get_placements().len(), 64);
        assert_eq!(state.get_image(1).unwrap().data, data);
        assert!(state.render_crops(&mut 0, None).is_empty());
    }

    #[test]
    fn crop_texture_budget_deduplicates_before_accounting() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(b"Gf=32,s=1,v=1,a=t,i=1;AQIDBA==")
            .unwrap();
        for id in 1..=3 {
            state
                .parse_graphics_payload_at(format!("Ga=p,i=1,p={id};").as_bytes(), 0, id)
                .unwrap();
        }
        let mut remaining = 5;
        assert_eq!(
            state.render_crops(&mut remaining, None),
            vec![(1, (0, 0, 1, 1))]
        );
        assert_eq!(remaining, 1);
        assert!(state.render_crops(&mut remaining, None).is_empty());
        assert_eq!(remaining, 1);
    }

    #[test]
    fn explicit_placement_delete_keeps_other_placements_and_image_data() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(b"Gf=32,s=1,v=1,a=T,i=10,p=1;AQIDBA==")
            .unwrap();
        state.parse_graphics_payload(b"Ga=p,i=10,p=2;").unwrap();
        state.parse_graphics_payload(b"Ga=d,d=i,i=10,p=1;").unwrap();
        assert_eq!(state.get_placements().len(), 1);
        assert_eq!(state.get_placements()[0].placement_id, Some(2));
        assert!(state.get_image(10).is_some());
    }

    #[test]
    fn lowercase_image_delete_allows_redisplay_without_retransmission() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(b"Gf=32,s=1,v=1,a=T,i=10,p=1;AQIDBA==")
            .unwrap();
        state.parse_graphics_payload(b"Ga=d,d=i,i=10;").unwrap();
        assert!(state.get_placements().is_empty());
        assert!(state.get_image(10).is_some());
        state.parse_graphics_payload(b"Ga=p,i=10,p=2;").unwrap();
        assert_eq!(state.get_placements().len(), 1);
    }

    #[test]
    fn repeated_named_placement_moves_instead_of_duplicating() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(b"Gf=32,s=1,v=1,a=t,i=10;AQIDBA==")
            .unwrap();
        state
            .parse_graphics_payload_at(b"Ga=p,i=10,p=7;", 2, 3)
            .unwrap();
        state
            .parse_graphics_payload_at(b"Ga=p,i=10,p=7;", 8, 9)
            .unwrap();
        assert_eq!(state.get_placements().len(), 1);
        assert_eq!(
            (state.get_placements()[0].col, state.get_placements()[0].row),
            (8, 9)
        );
    }

    #[test]
    fn anonymous_placements_do_not_claim_named_placement_ids() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(b"Gf=32,s=1,v=1,a=t,i=10;AQIDBA==")
            .unwrap();
        for command in [
            b"Ga=p,i=10;".as_slice(),
            b"Ga=p,i=10,p=0;",
            b"Ga=p,i=10,p=1;",
        ] {
            state.parse_graphics_payload(command).unwrap();
        }
        assert_eq!(state.get_placements().len(), 3);
        assert_eq!(
            state
                .get_placements()
                .iter()
                .filter(|p| p.placement_id.is_none())
                .count(),
            2
        );
    }

    #[test]
    fn successful_image_retransmission_drops_previous_placements() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(b"Gf=32,s=1,v=1,a=T,i=10,p=7;AQIDBA==")
            .unwrap();
        state
            .parse_graphics_payload(b"Gf=32,s=1,v=1,a=t,i=10;BQYHCA==")
            .unwrap();
        assert!(state.get_placements().is_empty());
        assert_eq!(state.get_image(10).unwrap().data, [5, 6, 7, 8]);
    }

    #[test]
    fn uppercase_scoped_delete_frees_data_only_after_last_placement() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(b"Gf=32,s=1,v=1,a=T,i=10,p=1;AQIDBA==")
            .unwrap();
        state.parse_graphics_payload(b"Ga=p,i=10,p=2;").unwrap();
        state.parse_graphics_payload(b"Ga=d,d=I,i=10,p=1;").unwrap();
        assert_eq!(state.get_placements().len(), 1);
        assert_eq!(state.total_image_memory, 4);
        state.parse_graphics_payload(b"Ga=d,d=I,i=10,p=2;").unwrap();
        assert!(state.get_image(10).is_none());
        assert_eq!(state.total_image_memory, 0);
        assert!(!state.access_order.contains(&(10, false)));
    }

    #[test]
    fn unknown_or_unaddressed_explicit_delete_is_non_destructive() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(b"Gf=32,s=1,v=1,a=T,i=10,p=1;AQIDBA==")
            .unwrap();
        for command in [
            b"Ga=d,d=x,i=10,x=1;".as_slice(),
            b"Ga=d,d=i;",
            b"Ga=d,d=i,i=0;",
        ] {
            assert!(state.parse_graphics_payload(command).is_err());
            assert_eq!(state.get_placements().len(), 1);
            assert_eq!(state.get_image(10).unwrap().data, [1, 2, 3, 4]);
        }
        state.parse_graphics_payload(b"Ga=d,i=10;").unwrap();
        assert!(
            state.get_image(10).is_none(),
            "legacy addressed delete still works"
        );
    }

    #[test]
    fn placement_identity_is_scoped_to_the_image_and_zero_is_anonymous() {
        let mut state = KittyGraphicsState::new();
        for id in [10, 20] {
            state
                .parse_graphics_payload(format!("Gf=32,s=1,v=1,a=T,i={id},p=7;AQIDBA==").as_bytes())
                .unwrap();
        }
        state
            .parse_graphics_payload_at(b"Ga=p,i=10,p=7;", 8, 9)
            .unwrap();
        assert_eq!(state.get_placements().len(), 2);
        assert_eq!(
            state
                .get_placements()
                .iter()
                .find(|p| p.image_id == 20)
                .unwrap()
                .col,
            0
        );
        state.parse_graphics_payload(b"Ga=p,i=10,p=0;").unwrap();
        state.parse_graphics_payload(b"Ga=p,i=10,p=0;").unwrap();
        assert_eq!(state.get_placements().len(), 4);
        state.parse_graphics_payload(b"Ga=d,d=i,i=10,p=0;").unwrap();
        assert_eq!(state.get_placements().len(), 1);
        assert_eq!(state.get_placements()[0].image_id, 20);
        assert!(state.get_image(10).is_some());
    }

    #[test]
    fn failed_retransmission_keeps_previous_placements_and_pixels() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(b"Gf=32,s=1,v=1,a=T,i=10,p=7;AQIDBA==")
            .unwrap();
        let generation = state.get_image(10).unwrap().generation;
        assert!(state
            .parse_graphics_payload(b"Gf=32,s=1,v=1,a=t,i=10;%%%invalid%%%")
            .is_err());
        assert_eq!(state.get_placements().len(), 1);
        assert_eq!(state.get_image(10).unwrap().generation, generation);
        assert_eq!(state.get_image(10).unwrap().data, [1, 2, 3, 4]);
    }

    #[test]
    fn explicit_delete_aborts_pending_upload_even_when_selector_is_unsupported() {
        for selector in ["i", "unsupported"] {
            let mut state = KittyGraphicsState::new();
            state
                .parse_graphics_payload(b"Gf=32,s=1,v=1,a=T,i=10,p=7;AQIDBA==")
                .unwrap();
            state
                .parse_graphics_payload(
                    format!("Gf=32,s=1,v=1,a=T,i=20,p=8,m=1;{CHUNK_HEAD}").as_bytes(),
                )
                .unwrap();
            let deleted =
                state.parse_graphics_payload(format!("Ga=d,d={selector},i=10;").as_bytes());
            assert_eq!(deleted.is_ok(), selector == "i");
            assert!(state.pending_placements.is_empty());
            assert!(state.chunked_target.is_none());
            assert!(state
                .parse_graphics_payload(format!("Gm=0;{CHUNK_TAIL}").as_bytes())
                .is_err());
            assert!(state.get_image(20).is_none());
            assert_eq!(state.get_image(10).unwrap().data, [1, 2, 3, 4]);
        }
    }

    #[test]
    fn failed_png_decode_preserves_existing_image_lifecycle() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(b"Gf=32,s=1,v=1,a=T,i=10,p=7;AQIDBA==")
            .unwrap();
        let generation = state.get_image(10).unwrap().generation;
        let mut truncated = png_bytes(1, 1);
        truncated.truncate(33); // Complete IHDR, missing compressed pixel data.
        assert!(state
            .parse_graphics_payload(format!("Gf=100,a=t,i=10;{}", encode(&truncated)).as_bytes())
            .is_err());
        assert_eq!(state.get_placements().len(), 1);
        assert_eq!(state.get_image(10).unwrap().generation, generation);
        assert_eq!(state.get_image(10).unwrap().data, [1, 2, 3, 4]);
    }

    #[test]
    fn standard_rgba_transmit_and_display_creates_placement() {
        let mut state = KittyGraphicsState::new();
        let data = [1, 2, 3, 4];

        state
            .parse_graphics_payload_at(
                format!("Gf=32,s=1,v=1,a=T,i=1;{}", encode(&data)).as_bytes(),
                6,
                3,
            )
            .unwrap();

        let image = state.get_image(1).unwrap();
        assert_eq!(image.format, Format::Rgba8);
        assert_eq!((image.width, image.height), (1, 1));
        assert_eq!(image.data, data);
        let placement = &state.get_placements()[0];
        assert_eq!(placement.image_id, 1);
        assert_eq!((placement.cols, placement.rows), (1, 1));
    }

    #[test]
    fn raw_rgb_is_expanded_to_rgba() {
        let mut state = KittyGraphicsState::new();
        let rgb = [10, 20, 30, 40, 50, 60];

        state
            .parse_graphics_payload(format!("Gf=24,s=2,v=1,a=t,i=2;{}", encode(&rgb)).as_bytes())
            .unwrap();

        assert_eq!(
            state.get_image(2).unwrap().data,
            [10, 20, 30, 255, 40, 50, 60, 255]
        );
    }

    #[test]
    fn raw_transfer_rejects_invalid_dimensions_and_lengths() {
        let mut state = KittyGraphicsState::new();
        let error = state
            .parse_graphics_payload(
                format!("Gf=32,s=0,v=1,a=t,i=3;{}", encode(&[1, 2, 3, 4])).as_bytes(),
            )
            .unwrap_err();
        assert!(error.contains("non-zero"), "{error}");
        assert!(state.get_image(3).is_none());

        let error = state
            .parse_graphics_payload(
                format!("Gf=32,s=1,v=1,a=t,i=4;{}", encode(&[1, 2, 3])).as_bytes(),
            )
            .unwrap_err();
        assert!(error.contains("does not match"), "{error}");
        assert!(state.get_image(4).is_none());
    }

    #[test]
    fn standard_continuation_inherits_identity_and_auto_placement() {
        let mut state = KittyGraphicsState::new();

        state
            .parse_graphics_payload_at(
                format!("Gf=32,s=1,v=1,a=T,i=9,m=1;{CHUNK_HEAD}").as_bytes(),
                2,
                4,
            )
            .unwrap();
        assert!(state.get_image(9).is_none());
        state
            .parse_graphics_payload(format!("Gm=0;{CHUNK_TAIL}").as_bytes())
            .unwrap();

        assert_eq!(state.get_image(9).unwrap().data, [1, 2, 3, 4]);
        assert_eq!(state.get_placements().len(), 1);
        let placement = &state.get_placements()[0];
        assert_eq!(placement.image_id, 9);
        // 首块的光标格决定屏幕位置，最后一块不再挪动它。
        assert_eq!((placement.col, placement.row), (2, 4));
    }

    #[test]
    fn failed_continuation_is_cleared_and_can_be_retried() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(format!("Gf=32,s=1,v=1,a=t,i=12,m=1;{CHUNK_HEAD}").as_bytes())
            .unwrap();

        assert!(state.parse_graphics_payload(b"Gm=0;%%%bad%%%").is_err());

        state
            .parse_graphics_payload(
                format!("Gf=32,s=1,v=1,a=t,i=12;{}", encode(&[1, 2, 3, 4])).as_bytes(),
            )
            .unwrap();
        assert_eq!(state.get_image(12).unwrap().data, [1, 2, 3, 4]);
    }

    // ---- defect (a): x=/y= are a source crop, not a screen position --------

    #[test]
    fn x_and_y_crop_the_source_image_and_do_not_move_it_on_screen() {
        let mut state = KittyGraphicsState::new();
        // 2x2 RGBA: 每个像素用它的行列编码。
        let pixels = [
            0, 0, 0, 255, 1, 0, 0, 255, // row 0
            0, 1, 0, 255, 1, 1, 0, 255, // row 1
        ];
        state
            .parse_graphics_payload_at(
                format!("Gf=32,s=2,v=2,a=T,i=20,x=1,y=1;{}", encode(&pixels)).as_bytes(),
                7,
                5,
            )
            .unwrap();

        let placement = &state.get_placements()[0];
        // 屏幕位置来自光标，x=/y= 没有参与。
        assert_eq!((placement.col, placement.row), (7, 5));
        assert_eq!((placement.src_x, placement.src_y), (1, 1));

        let image = state.get_image(20).unwrap();
        let crop = placement_crop(image, placement).unwrap();
        assert_eq!(crop, (1, 1, 1, 1));
        assert_eq!(crop_rgba(image, crop), [1, 1, 0, 255]);
    }

    #[test]
    fn a_crop_outside_the_image_yields_no_pixels() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(
                format!("Gf=32,s=1,v=1,a=T,i=21,x=4,y=0;{}", encode(&[1, 2, 3, 4])).as_bytes(),
            )
            .unwrap();
        let image = state.get_image(21).unwrap();
        assert!(placement_crop(image, &state.get_placements()[0]).is_none());
    }

    #[test]
    fn w_and_h_clamp_to_the_image_and_zero_means_to_the_edge() {
        let mut state = KittyGraphicsState::new();
        let pixels = vec![7u8; 2 * 2 * 4];
        state
            .parse_graphics_payload(
                format!("Gf=32,s=2,v=2,a=T,i=22,w=0,h=99;{}", encode(&pixels)).as_bytes(),
            )
            .unwrap();
        let image = state.get_image(22).unwrap();
        let placement = &state.get_placements()[0];
        assert_eq!(placement.src_width, None);
        assert_eq!(placement.src_height, Some(99));
        assert_eq!(placement_crop(image, placement).unwrap(), (0, 0, 2, 2));
    }

    // ---- defect (b): t= is validated ---------------------------------------

    #[test]
    fn a_file_transport_is_reported_as_unsupported_not_silently_decoded() {
        let mut state = KittyGraphicsState::new();
        let error = state
            .parse_graphics_payload(
                format!("Gf=32,t=f,s=1,v=1,a=T,i=30;{}", encode(b"/tmp/image.png")).as_bytes(),
            )
            .unwrap_err();

        assert!(error.contains("transport"), "{error}");
        assert!(state.get_image(30).is_none());
        assert_eq!(
            responses(&mut state),
            "\x1b_Gi=30;ENOTSUP:unsupported kitty graphics transport\x1b\\"
        );
    }

    #[test]
    fn a_query_may_not_ask_for_a_shared_memory_transport() {
        let mut state = KittyGraphicsState::new();
        assert!(state
            .parse_graphics_payload(b"Ga=q,t=s,i=31,f=32,s=1,v=1;AAAA")
            .is_err());
        assert!(responses(&mut state).contains("ENOTSUP"));
    }

    // ---- defect (c): the responder ----------------------------------------

    #[test]
    fn an_addressed_command_is_answered_and_an_anonymous_one_is_not() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(
                format!("Gf=32,s=1,v=1,a=t,i=40;{}", encode(&[1, 2, 3, 4])).as_bytes(),
            )
            .unwrap();
        assert_eq!(responses(&mut state), "\x1b_Gi=40;OK\x1b\\");

        state
            .parse_graphics_payload(
                format!("Gf=32,s=1,v=1,a=t;{}", encode(&[1, 2, 3, 4])).as_bytes(),
            )
            .unwrap_err();
        assert_eq!(responses(&mut state), "");
    }

    #[test]
    fn a_query_is_answered_ok_and_echoes_a_non_zero_placement() {
        let mut state = KittyGraphicsState::new();
        state.parse_graphics_payload(b"Ga=q,i=41,p=7").unwrap();
        assert_eq!(responses(&mut state), "\x1b_Gi=41,p=7;OK\x1b\\");

        state.parse_graphics_payload(b"Ga=q,I=42,p=0").unwrap();
        assert_eq!(responses(&mut state), "\x1b_GI=42;OK\x1b\\");
    }

    #[test]
    fn quiet_one_suppresses_ok_and_quiet_two_also_suppresses_errors() {
        let mut state = KittyGraphicsState::new();
        state.parse_graphics_payload(b"Ga=q,i=43,q=1").unwrap();
        assert_eq!(responses(&mut state), "");

        state.parse_graphics_payload(b"Ga=p,i=44,q=1").unwrap_err();
        assert_eq!(
            responses(&mut state),
            "\x1b_Gi=44;ENOENT:kitty image 44 does not exist\x1b\\"
        );

        state.parse_graphics_payload(b"Ga=p,i=45,q=2").unwrap_err();
        assert_eq!(responses(&mut state), "");
    }

    #[test]
    fn a_command_rejected_before_parsing_is_still_answered() {
        let mut state = KittyGraphicsState::new();
        // 控制段超长：核心在读控制对之前就拒绝，responder 仍要能回话。
        let payload = format!("Gi=46,{}", "x".repeat(protocol::MAX_CONTROL_BYTES));
        state
            .parse_graphics_payload(payload.as_bytes())
            .unwrap_err();
        assert!(responses(&mut state).starts_with("\x1b_Gi=46;EINVAL:"));
    }

    #[test]
    fn a_failing_final_chunk_is_answered_with_the_transfers_identity() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(format!("Gf=32,s=1,v=1,a=t,i=47,m=1;{CHUNK_HEAD}").as_bytes())
            .unwrap();
        // 首块只是被缓存，不应答。
        assert_eq!(responses(&mut state), "");

        state.parse_graphics_payload(b"Gm=0;%%%bad%%%").unwrap_err();
        // 最后一块没有 i=，身份从在途传输借来。
        assert!(responses(&mut state).starts_with("\x1b_Gi=47;EINVAL:"));
    }

    #[test]
    fn a_completed_chunked_transfer_is_answered_once() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(format!("Gf=32,s=1,v=1,a=t,i=48,m=1;{CHUNK_HEAD}").as_bytes())
            .unwrap();
        state
            .parse_graphics_payload(format!("Gm=0;{CHUNK_TAIL}").as_bytes())
            .unwrap();
        assert_eq!(responses(&mut state), "\x1b_Gi=48;OK\x1b\\");
    }

    // ---- standardizations core adopted -------------------------------------

    #[test]
    fn a_missing_format_now_means_rgba_not_png() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(
                format!("Gs=1,v=1,a=t,i=50;{}", encode(&[1, 2, 3, 4])).as_bytes(),
            )
            .unwrap();
        assert_eq!(state.get_image(50).unwrap().format, Format::Rgba8);
    }

    #[test]
    fn non_standard_format_aliases_are_gone() {
        let mut state = KittyGraphicsState::new();
        for alias in ["png", "jpeg", "jpg", "webp", "rgb", "rgba"] {
            let payload = format!("Gf={alias},s=1,v=1,a=t,i=51;{}", encode(&[1, 2, 3, 4]));
            let error = state
                .parse_graphics_payload(payload.as_bytes())
                .unwrap_err();
            assert!(error.contains("format"), "{alias}: {error}");
        }
        assert!(state.get_image(51).is_none());
    }

    #[test]
    fn png_transfers_decode_through_the_shared_ihdr_sniff() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(
                format!("Gf=100,a=t,i=52;{}", encode(&png_bytes(3, 2))).as_bytes(),
            )
            .unwrap();
        let image = state.get_image(52).unwrap();
        assert_eq!((image.width, image.height), (3, 2));
        assert_eq!(image.data.len(), 3 * 2 * 4);

        let error = state
            .parse_graphics_payload(format!("Gf=100,a=t,i=53;{}", encode(b"not a PNG")).as_bytes())
            .unwrap_err();
        assert!(error.contains("PNG"), "{error}");
    }

    #[test]
    fn dimensions_up_to_the_shared_cap_are_accepted() {
        // 旧的 8192 上限已被核心的 16384 取代。
        let mut state = KittyGraphicsState::new();
        let error = state
            .parse_graphics_payload(b"Gf=32,s=9000,v=1,a=t,i=54;AAAA")
            .unwrap_err();
        // 9000 > 8192：不再因为边长被拒，而是因为字节数对不上。
        assert!(error.contains("does not match"), "{error}");

        let error = state
            .parse_graphics_payload(b"Gf=32,s=16385,v=1,a=t,i=55;AAAA")
            .unwrap_err();
        assert!(error.contains("exceeds the configured limits"), "{error}");
    }

    #[test]
    fn id_and_number_are_mutually_exclusive() {
        let mut state = KittyGraphicsState::new();
        let error = state
            .parse_graphics_payload(b"Gf=32,s=1,v=1,a=t,i=56,I=57;AQIDBA==")
            .unwrap_err();
        assert!(error.contains("mutually exclusive"), "{error}");
    }

    #[test]
    fn placements_stay_sorted_by_z_index() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(
                format!("Gf=32,s=1,v=1,a=T,i=60,z=5;{}", encode(&[1, 2, 3, 4])).as_bytes(),
            )
            .unwrap();
        state
            .parse_graphics_payload(
                format!("Gf=32,s=1,v=1,a=T,i=61,z=-1;{}", encode(&[1, 2, 3, 4])).as_bytes(),
            )
            .unwrap();

        let placements = state.get_placements();
        assert_eq!(placements[0].z_index, -1);
        assert_eq!(placements[1].z_index, 5);
    }

    #[test]
    fn a_placement_for_a_missing_image_is_reported_instead_of_stored() {
        let mut state = KittyGraphicsState::new();
        let error = state
            .parse_graphics_payload(b"Ga=p,i=70,c=2,r=1")
            .unwrap_err();
        assert!(error.contains("does not exist"), "{error}");
        assert!(state.get_placements().is_empty());
    }

    #[test]
    fn deleting_an_image_drops_its_placements_and_frees_its_memory() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(
                format!("Gf=32,s=1,v=1,a=T,i=71;{}", encode(&[1, 2, 3, 4])).as_bytes(),
            )
            .unwrap();
        assert_eq!(state.image_count(), 1);

        state.parse_graphics_payload(b"Ga=d,d=I,i=71").unwrap();
        assert_eq!(state.image_count(), 0);
        assert!(state.get_placements().is_empty());
    }

    #[test]
    fn a_terminal_reset_drops_an_unfinished_transfer_without_a_clock() {
        let mut state = KittyGraphicsState::new();
        state
            .parse_graphics_payload(format!("Gf=32,s=1,v=1,a=t,i=80,m=1;{CHUNK_HEAD}").as_bytes())
            .unwrap();

        state.reset_transfers();

        // 复位之后续块无处可去。
        let error = state
            .parse_graphics_payload(format!("Gm=0;{CHUNK_TAIL}").as_bytes())
            .unwrap_err();
        assert!(error.contains("without a transfer in progress"), "{error}");
        assert!(state.get_image(80).is_none());
    }

    #[test]
    fn the_response_buffer_is_bounded() {
        let mut state = KittyGraphicsState::new();
        for _ in 0..8000 {
            let _ = state.parse_graphics_payload(b"Ga=q,i=90");
        }
        assert!(state.take_responses().len() <= MAX_PENDING_RESPONSE_BYTES);
    }

    #[test]
    fn protocol_error_text_strips_controls_and_visual_spoofing() {
        let shown = bound_protocol_message("failed \u{1b}[31m\u{202e}png");
        assert!(!shown.contains('\u{1b}'));
        assert!(!shown.contains('\u{202e}'));
        assert!(shown.contains('\u{fffd}'));
        assert!(shown.starts_with("failed "));
        let overflow =
            bound_protocol_message(&format!("{}z", "x".repeat(MAX_RESPONSE_MESSAGE_CHARS)));
        assert_eq!(overflow.chars().count(), MAX_RESPONSE_MESSAGE_CHARS);
        assert!(!overflow.contains('z'));
        let mut state = KittyGraphicsState::new();
        state.reject_graphics_payload(b"Ga=q,i=7", "failed \u{202e}png");
        let response = String::from_utf8(state.take_responses()).expect("responses are UTF-8");
        assert!(response.contains("EINVAL"));
        assert!(!response.contains('\u{fffd}'));
        assert!(!response.contains('\u{202e}'));
        assert!(!response.contains("failed"));
    }
}

#[cfg(test)]
mod title_oracle_screen_tests {
    use super::*;

    #[test]
    fn observer_keeps_same_numeric_id_in_its_real_screen() {
        let mut graphics = KittyGraphicsState::new();
        graphics
            .parse_graphics_payload_at(b"Ga=T,f=32,s=1,v=1,i=41;AQIDBA==", 0, 0)
            .unwrap();
        let anchors = [RawRowId::new(1)];
        graphics
            .parse_graphics_payload_at_position(
                b"Ga=T,f=32,s=1,v=1,i=41;BQYHCA==",
                PlacementPosition {
                    col: 0,
                    row: 0,
                    buffer_row: 0,
                    alternate_rows: Some(&anchors),
                },
            )
            .unwrap();
        let primary = graphics.title_oracle_snapshot(false);
        let alternate = graphics.title_oracle_snapshot(true);
        assert!(primary["images"]
            .as_str()
            .unwrap()
            .contains("data: [1, 2, 3, 4]"));
        assert!(!primary["images"]
            .as_str()
            .unwrap()
            .contains("data: [5, 6, 7, 8]"));
        assert!(alternate["images"]
            .as_str()
            .unwrap()
            .contains("data: [5, 6, 7, 8]"));
        assert!(!alternate["images"]
            .as_str()
            .unwrap()
            .contains("data: [1, 2, 3, 4]"));
        assert_eq!(primary["access_order"], serde_json::json!([41]));
        assert_eq!(alternate["access_order"], serde_json::json!([41]));

        let placements = graphics.get_placements();
        let alternate_only: Vec<_> = placements
            .iter()
            .filter(|p| p.is_on_screen(true))
            .cloned()
            .collect();
        let archived = graphics.title_oracle_images_for_placements(&alternate_only);
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].1.data, [5, 6, 7, 8]);
        let mut both = placements.to_vec();
        both.extend_from_slice(placements);
        let archived = graphics.title_oracle_images_for_placements(&both);
        assert_eq!(archived.len(), 2);
        assert_eq!(archived[0].1.data, [1, 2, 3, 4]);
        assert_eq!(archived[1].1.data, [5, 6, 7, 8]);
    }
}
