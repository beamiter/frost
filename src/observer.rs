//! Presentation-only capabilities. No PTY, terminal VM, write, resize or close-owner API.
use crate::{
    kitty_graphics::StreamPreroll,
    terminal::{CursorShape, DynamicColorPalette, ProjectedViewport},
    terminal_view::KittyRender,
};
use std::sync::{Arc, OnceLock};

pub(crate) const MAX_VIEWS: usize = 8;

#[path = "observer_identity.rs"]
mod identity;
pub(crate) use identity::{role, title, Role, Target};

#[derive(Clone)]
pub(crate) struct Frame {
    pub projection: Arc<ProjectedViewport>,
    pub cursor: (usize, usize),
    pub cursor_visible: bool,
    pub cursor_shape: CursorShape,
    pub palette: DynamicColorPalette,
    pub foreground: Option<(u8, u8, u8)>,
    pub background: Option<(u8, u8, u8)>,
    pub cursor_color: Option<(u8, u8, u8)>,
    pub images: Vec<KittyRender>,
}

/// Keep the same video handle and rendering path, but never let a mirror's
/// software draw or GPU completion release the owner's playback clock.
pub(crate) fn detach_stream_acks(images: &mut [KittyRender]) {
    static READY: OnceLock<Arc<StreamPreroll>> = OnceLock::new();
    for image in images {
        if let Some(stream) = &mut image.stream {
            *stream = Arc::clone(READY.get_or_init(|| {
                let token = Arc::new(StreamPreroll::default());
                token.drawn();
                token
            }));
        }
    }
}

pub(crate) struct View {
    pub target: Target,
    pub pid: i32,
    pub latest: Frame,
    pub closed: bool,
}

#[test]
fn observer_paints_video_without_acknowledging_the_owner() {
    let now = std::time::Instant::now();
    let owner = Arc::new(StreamPreroll::default());
    let handle = iced::advanced::image::Handle::from_rgba(1, 1, vec![0, 0, 0, 255]);
    let mut images = [KittyRender {
        stream: Some(owner.clone()),
        handle: handle.clone(),
        col: 0,
        row: 0,
        cols: 1,
        rows: 1,
        id: 1,
        px_w: 1,
        px_h: 1,
    }];
    detach_stream_acks(&mut images);
    assert_eq!(images[0].handle.id(), handle.id());
    let mirror = images[0].stream.as_ref().unwrap();
    assert!(!mirror.needs_ack(), "no WGPU completion for the mirror");
    mirror.drawn(); // Software fallback.
    assert!(owner.waiting(now));
    owner.drawn();
    assert!(!owner.waiting(now));
}
