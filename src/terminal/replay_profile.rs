//! Independently specified, reviewed changes from the historical Frost profile.
//! This only predicts explicitly affected sealed lanes. Actual bytes stay opaque.
use serde_json::Value;
use std::{io, sync::LazyLock};

#[derive(Clone, Copy)]
pub(crate) enum Corpus {
    Title,
    Color,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Changes {
    pub sync_reset: usize,
    pub screen_transfer: usize,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

const PENDING_ASSEMBLER: &str = "Assembler { caps: Caps { max_encoded_bytes: 67108864, max_decoded_bytes: 67108864, max_dimension: 16384, max_control_bytes: 16384, max_pending_bytes: 67108864 }, in_flight: {42: Pending { format: Rgba8, declared: Some((1, 1)), display: true, id: Some(42), number: None, placement: None, quiet: 0, encoded: [65, 81, 73, 68] }}, anonymous: None, current: Some(Id(42)), pending_bytes: 4 }";
const EMPTY_ASSEMBLER: &str = "Assembler { caps: Caps { max_encoded_bytes: 67108864, max_decoded_bytes: 67108864, max_dimension: 16384, max_control_bytes: 16384, max_pending_bytes: 67108864 }, in_flight: {}, anonymous: None, current: None, pending_bytes: 0 }";
const PENDING_TARGET: &str = "Some(ResponseTarget { image_id: Some(42), image_number: None, placement_id: None, quiet: 0, quiet_specified: false })";

// The seeded Kitty transfer contains raw RGBA bytes, with no o=z option.
// After applying screen retirement, only this exact historical pending
// assembly gains the shared engine's explicit compression flag.
const COMPRESSION_FIELD: &str = "compressed: false, ";
pub(crate) const COMPRESSION_BYTES: u64 = COMPRESSION_FIELD.len() as u64;

pub(crate) fn model_pending_compression(record: &mut Value) -> io::Result<bool> {
    let assembler = record
        .pointer_mut("/1/kitty_graphics/assembler")
        .ok_or_else(|| invalid("missing graphics assembler"))?;
    match assembler.as_str() {
        Some(EMPTY_ASSEMBLER) => Ok(false),
        Some(PENDING_ASSEMBLER) => {
            *assembler = PENDING_ASSEMBLER
                .replacen("declared:", &format!("{COMPRESSION_FIELD}declared:"), 1)
                .into();
            Ok(true)
        }
        _ => Err(invalid("unexpected sealed graphics assembly")),
    }
}

// Both sealed observers project a regular viewport, never a fractional
// canvas. Its value already records canvas_head: false. Frost fa03985 added
// that same bit to the *key* so these two cache entries cannot alias.
const CANVAS_HEAD_FIELD: &str = "canvas_head: false, ";
pub(crate) const CANVAS_HEAD_BYTES: u64 = CANVAS_HEAD_FIELD.len() as u64;

pub(crate) fn model_viewport_cache_key(record: &mut Value) -> io::Result<bool> {
    const PREFIX: &str = "Some((ProjectedViewportCacheKey { ";
    let Some(Value::String(cache)) = record.pointer_mut("/1/projected_viewport_cache") else {
        return Err(invalid("missing sealed viewport cache"));
    };
    if cache == "None" {
        return Ok(false);
    }
    if !cache
        .strip_prefix(PREFIX)
        .is_some_and(|key| key.starts_with("cursor: Cursor { "))
        || !cache.ends_with(", canvas_head: false }))")
    {
        return Err(invalid("unexpected sealed viewport cache"));
    }
    cache.insert_str(PREFIX.len(), CANVAS_HEAD_FIELD);
    Ok(true)
}

// The corpus cases below contain ordinary OSC replies, CSI screen controls and
// RIS/DECSTR. The seeded m=1 APC has already ended with ST. Thus this policy is
// screen ownership retirement (Frost 3d93e346), never parser AbandonApc.
// Both replay emitters explicitly select replay_legacy_alternate. Its repeated
// DEC sets preserve the existing alternate; its real entry clears that screen.
fn boundaries(input: &[u8], mut alternate: bool) -> (bool, bool, bool) {
    let mut ris = false;
    let mut retired = false;
    for at in 0..input.len() {
        let suffix = &input[at..];
        if suffix.starts_with(b"\x1bc") {
            ris = true;
            retired = true;
            alternate = false;
        }
        for (set, sequence) in [
            (true, b"\x1b[?47h".as_slice()),
            (false, b"\x1b[?47l".as_slice()),
            (true, b"\x1b[?1047h".as_slice()),
            (false, b"\x1b[?1047l".as_slice()),
            (true, b"\x1b[?1049h".as_slice()),
            (false, b"\x1b[?1049l".as_slice()),
        ] {
            if suffix.starts_with(sequence) {
                retired |= alternate != set;
                alternate = set;
            }
        }
    }
    (ris, retired, alternate)
}

pub(crate) fn model(
    record: &mut Value,
    corpus: Corpus,
    partition_ends: fn(usize, usize, bool) -> Vec<usize>,
) -> io::Result<Changes> {
    let id = record[0]
        .as_str()
        .ok_or_else(|| invalid("profile record ID"))?;
    let Some((case_id, tail)) = id.split_once("_seed_") else {
        return Ok(Changes::default());
    };
    let admitted = match corpus {
        Corpus::Title => matches!(case_id, "ris" | "alt47" | "alt1047" | "alt1049"),
        Corpus::Color => matches!(
            case_id,
            "primary_ris"
                | "alt_47_none"
                | "alt_47_ris"
                | "alt_47_decstr"
                | "alt_1047_none"
                | "alt_1047_ris"
                | "alt_1047_decstr"
                | "alt_1049_none"
                | "alt_1049_ris"
                | "alt_1049_decstr"
        ),
    };
    if !admitted {
        return Ok(Changes::default());
    }
    let (seed, tail) = tail
        .split_once("_schedule_")
        .ok_or_else(|| invalid("profile seed"))?;
    let seed: usize = seed.parse().map_err(|_| invalid("profile seed number"))?;
    let (schedule, feed) = match corpus {
        Corpus::Title => tail.split_once("_feed_"),
        Corpus::Color => tail.split_once("_op_0_feed_"),
    }
    .ok_or_else(|| invalid("profile schedule/feed"))?;
    let schedule: usize = schedule
        .parse()
        .map_err(|_| invalid("profile schedule number"))?;
    let feed: usize = feed.parse().map_err(|_| invalid("profile feed number"))?;
    if seed > 3 || schedule > 5 {
        return Err(invalid("profile seed/schedule bound"));
    }
    static TITLE: LazyLock<Value> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../tests/fixtures/title_golden/corpus.json"
        ))
        .expect("sealed title corpus")
    });
    static COLOR: LazyLock<Value> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../tests/fixtures/color_golden/corpus.json"
        ))
        .expect("sealed color corpus")
    });
    let source = match corpus {
        Corpus::Title => &*TITLE,
        Corpus::Color => &*COLOR,
    };
    let case = source["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["id"] == case_id)
        .ok_or_else(|| invalid("profile case missing"))?;
    let hex = match corpus {
        Corpus::Title => case["bytes_hex"].as_str(),
        Corpus::Color => {
            if case["operations"].as_array().map(Vec::len) != Some(1) {
                return Err(invalid("profile requires one prescribed wire operation"));
            }
            case["operations"][0]["feed_hex"].as_str()
        }
    }
    .ok_or_else(|| invalid("profile wire input"))?;
    let input = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).map_err(|_| invalid("profile hex")))
        .collect::<io::Result<Vec<_>>>()?;
    let end = *partition_ends(input.len(), schedule, case["partition_policy"] == "bulk")
        .get(feed)
        .ok_or_else(|| invalid("profile feed boundary"))?;
    let (ris, retired, alternate) = boundaries(&input[..end], seed & 1 != 0);
    let lanes = record[1]
        .as_object_mut()
        .ok_or_else(|| invalid("profile lanes"))?;
    if lanes["use_alt_buffer"] != Value::String(alternate.to_string()) {
        return Err(invalid(
            "profile screen owner does not match prescribed input",
        ));
    }
    let mut changes = Changes::default();
    // Frost 73f6596 fixes RIS's stale synchronized-output hold. Only the
    // deliberately synchronized seed2/3 can differ from the historical record.
    if ris && seed >= 2 {
        if lanes["sync_output_active"] != "true" || lanes["sync_output_start"] != true {
            return Err(invalid("unexpected legacy synchronized RIS state"));
        }
        lanes.insert("sync_output_active".into(), "false".into());
        lanes.insert("sync_output_start".into(), false.into());
        changes.sync_reset = 1;
    }
    if retired {
        let graphics = lanes
            .get_mut("kitty_graphics")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| invalid("profile graphics lanes"))?;
        if graphics["assembler"] == PENDING_ASSEMBLER {
            let (row, buffer_row) = if seed & 1 != 0 { (0, 8) } else { (4, 12) };
            let pending = format!("[(42, PlacementRequest {{ placement_id: None, col: 3, row: {row}, buffer_row: {buffer_row}, cols: 1, rows: 1, src_x: 0, src_y: 0, src_width: None, src_height: None, z: 0 }})]");
            if graphics["pending_placements"] != pending
                || graphics["chunked_target"] != PENDING_TARGET
                || graphics["responses"] != serde_json::json!([])
            {
                return Err(invalid("unexpected legacy pending screen transfer"));
            }
            graphics.insert("assembler".into(), EMPTY_ASSEMBLER.into());
            graphics.insert("pending_placements".into(), "[]".into());
            graphics.insert("chunked_target".into(), "None".into());
            changes.screen_transfer = 1;
        } else if graphics["assembler"] != EMPTY_ASSEMBLER {
            return Err(invalid("unexpected legacy graphics assembly"));
        }
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::{
        boundaries, model, Changes, Corpus, EMPTY_ASSEMBLER, PENDING_ASSEMBLER, PENDING_TARGET,
    };
    use serde_json::json;

    fn whole_input(length: usize, _: usize, _: bool) -> Vec<usize> {
        vec![length]
    }

    #[test]
    fn viewport_key_prediction_requires_a_legacy_key_and_a_regular_viewport() {
        let original = "Some((ProjectedViewportCacheKey { cursor: Cursor { row: 4 } }, ProjectedViewport { document_rows: 13, canvas_head: false }))";
        let mut record = json!(["seed_0", {"projected_viewport_cache": original}]);
        assert!(super::model_viewport_cache_key(&mut record).unwrap());
        assert_eq!(
            record[1]["projected_viewport_cache"],
            "Some((ProjectedViewportCacheKey { canvas_head: false, cursor: Cursor { row: 4 } }, ProjectedViewport { document_rows: 13, canvas_head: false }))"
        );
        assert!(super::model_viewport_cache_key(&mut record).is_err());
        record[1]["projected_viewport_cache"] = original.replace("false", "true").into();
        assert!(super::model_viewport_cache_key(&mut record).is_err());
        record[1]["projected_viewport_cache"] = "None".into();
        assert!(!super::model_viewport_cache_key(&mut record).unwrap());
        assert_eq!(record[1]["projected_viewport_cache"], "None");
    }

    #[test]
    fn only_the_sealed_raw_graphics_transfer_gains_a_compression_flag() {
        let mut record = json!(["seed_0", {"kitty_graphics":{"assembler": PENDING_ASSEMBLER}}]);
        assert!(super::model_pending_compression(&mut record).unwrap());
        let current = record[1]["kitty_graphics"]["assembler"].as_str().unwrap();
        assert!(current.contains("format: Rgba8, compressed: false, declared: Some((1, 1))"));
        assert_eq!(current.len(), PENDING_ASSEMBLER.len() + 19);
        assert!(super::model_pending_compression(&mut record).is_err());
        record[1]["kitty_graphics"]["assembler"] = EMPTY_ASSEMBLER.into();
        assert!(!super::model_pending_compression(&mut record).unwrap());
        assert_eq!(record[1]["kitty_graphics"]["assembler"], EMPTY_ASSEMBLER);
    }

    #[test]
    fn profile_retirement_requires_a_real_legacy_owner_change_or_ris() {
        assert_eq!(boundaries(b"\x1b]10;?\x07", false), (false, false, false));
        assert_eq!(boundaries(b"\x1b[?47", false), (false, false, false));
        assert_eq!(boundaries(b"\x1b[?47h", false), (false, true, true));
        assert_eq!(boundaries(b"\x1b[?47h", true), (false, false, true));
        assert_eq!(boundaries(b"\x1b[?1047h", true), (false, false, true));
        assert_eq!(boundaries(b"\x1b[?47l", false), (false, false, false));
        assert_eq!(boundaries(b"\x1b[?1049h", true), (false, false, true));
        assert_eq!(boundaries(b"\x1b[?1047l", true), (false, true, false));
        assert_eq!(boundaries(b"\x1bc", true), (true, true, false));
    }

    #[test]
    fn current_profile_predicts_only_the_prescribed_pending_transfer_fields() {
        let original = json!(["alt47_seed_0_schedule_0_feed_0", {
            "use_alt_buffer":"false", "unchanged":"rendered evidence",
            "kitty_graphics":{
                "assembler":PENDING_ASSEMBLER,
                "pending_placements":"[(42, PlacementRequest { placement_id: None, col: 3, row: 4, buffer_row: 12, cols: 1, rows: 1, src_x: 0, src_y: 0, src_width: None, src_height: None, z: 0 })]",
                "chunked_target":PENDING_TARGET, "responses":[],
                "images":"completed RGBA evidence", "placements":"completed geometry evidence"
            }
        }]);
        let mut predicted = original.clone();
        assert_eq!(
            model(&mut predicted, Corpus::Title, whole_input).unwrap(),
            Changes {
                sync_reset: 0,
                screen_transfer: 1
            }
        );
        assert_eq!(predicted[1]["kitty_graphics"]["assembler"], EMPTY_ASSEMBLER);
        assert_eq!(predicted[1]["kitty_graphics"]["pending_placements"], "[]");
        assert_eq!(predicted[1]["kitty_graphics"]["chunked_target"], "None");
        assert_eq!(
            predicted[1]["kitty_graphics"]["images"],
            original[1]["kitty_graphics"]["images"]
        );
        assert_eq!(
            predicted[1]["kitty_graphics"]["placements"],
            original[1]["kitty_graphics"]["placements"]
        );
        assert_eq!(predicted[1]["unchanged"], original[1]["unchanged"]);
        let mut foreign = original.clone();
        foreign[1]["kitty_graphics"]["chunked_target"] = "foreign transfer".into();
        assert!(model(&mut foreign, Corpus::Title, whole_input).is_err());
        let mut unrelated = original.clone();
        unrelated[0] = "unrelated_seed_0_schedule_0_feed_0".into();
        let unchanged = unrelated.clone();
        assert_eq!(
            model(&mut unrelated, Corpus::Title, whole_input).unwrap(),
            Changes::default()
        );
        assert_eq!(unrelated, unchanged);
    }

    #[test]
    fn current_profile_ris_requires_the_exact_historical_sync_hold() {
        let original = json!(["ris_seed_2_schedule_0_feed_0",{
            "use_alt_buffer":"false", "sync_output_active":"true", "sync_output_start":true,
            "kitty_graphics":{"assembler":EMPTY_ASSEMBLER}, "unchanged":"cursor/frame evidence"
        }]);
        let mut predicted = original.clone();
        assert_eq!(
            model(&mut predicted, Corpus::Title, whole_input).unwrap(),
            Changes {
                sync_reset: 1,
                screen_transfer: 0
            }
        );
        assert_eq!(predicted[1]["sync_output_active"], "false");
        assert_eq!(predicted[1]["sync_output_start"], false);
        assert_eq!(predicted[1]["unchanged"], original[1]["unchanged"]);
        let mut invalid = original;
        invalid[1]["sync_output_start"] = false.into();
        assert!(model(&mut invalid, Corpus::Title, whole_input).is_err());
    }
}
