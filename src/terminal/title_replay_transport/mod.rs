use super::super::replay_frame_debug::profile::{
    model_pending_compression, model_viewport_cache_key, CANVAS_HEAD_BYTES, COMPRESSION_BYTES,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
};
fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}
pub const COMPRESSED_BYTES: u64 = 3_501_727;
pub const COMPRESSED_SHA: &str = "8dd591c50ade8546d6d438e1c08837ceaf59c2d2e9462bd9209e75987051887b";
pub const RAW_BYTES: u64 = 3_775_893_628;
pub const RAW_SHA: &str = "1f67b934245c3a2d305e65b9527027e6e55b79af5c6b1417ab4ebfc5f2d3af08";
pub const RECORDS: usize = 53_992;
pub const MAX_RECORD: u64 = 92_682;
pub const ACTUAL_COMPRESSED_LIMIT: u64 = 64 * 1024 * 1024;
const PENDING_RECORDS: usize = 53_296;
const VIEWPORT_CACHE_RECORDS: usize = 53_832;
include!("lanes.rs");
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn bounded_fixture(path: &Path) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    if file.metadata()?.len() != COMPRESSED_BYTES {
        return Err(invalid("fixture compressed length"));
    }
    let mut data = Vec::with_capacity(COMPRESSED_BYTES as usize);
    file.take(COMPRESSED_BYTES + 1).read_to_end(&mut data)?;
    if data.len() as u64 != COMPRESSED_BYTES || hash(&data) != COMPRESSED_SHA {
        return Err(invalid("fixture compressed SHA/length"));
    }
    Ok(data)
}
struct Records<R: BufRead> {
    reader: R,
    max_record: u64,
    max_bytes: u64,
    bytes: u64,
    count: usize,
    digest: Sha256,
}
impl<R: BufRead> Records<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            max_record: MAX_RECORD,
            max_bytes: RAW_BYTES,
            bytes: 0,
            count: 0,
            digest: Sha256::new(),
        }
    }
    fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut record = Vec::new();
        // Bound allocation even if an adversarial stream omits LF entirely.
        self.reader
            .by_ref()
            .take(self.max_record + 1)
            .read_until(b'\n', &mut record)?;
        if record.is_empty() {
            return Ok(None);
        }
        self.bytes = self
            .bytes
            .checked_add(record.len() as u64)
            .ok_or_else(|| invalid("size overflow"))?;
        self.count += 1;
        if record.len() as u64 > self.max_record
            || record.last() != Some(&b'\n')
            || self.bytes > self.max_bytes
            || self.count > RECORDS
        {
            return Err(invalid("record/total/count bound or missing LF"));
        }
        self.digest.update(&record);
        Ok(Some(record))
    }
    fn checked_finish(self) -> io::Result<R> {
        self.checked_finish_against(RAW_BYTES, RAW_SHA)
    }

    fn checked_finish_against(self, bytes: u64, sha: &str) -> io::Result<R> {
        if self.bytes != bytes
            || self.count != RECORDS
            || format!("{:x}", self.digest.finalize()) != sha
        {
            return Err(invalid("canonical SHA/length/count mismatch"));
        }
        Ok(self.reader)
    }
}

// CSI 22 $ t starts below this five-row screen. The engine rejects the
// rectangle, preserving the original grid and row versions byte for byte.
fn check_rectangular_probe(record: &serde_json::Value) -> io::Result<bool> {
    let id = record[0].as_str().ok_or_else(|| invalid("record ID"))?;
    let Some(case) = id.strip_prefix("csi_admission_seed_") else {
        return Ok(false);
    };
    let (seed, partition) = case
        .split_once("_schedule_")
        .ok_or_else(|| invalid("probe seed"))?;
    if !matches!(seed, "0" | "2") {
        return Ok(false);
    }
    let (schedule, feed) = partition
        .split_once("_feed_")
        .ok_or_else(|| invalid("probe partition"))?;
    let schedule: usize = schedule.parse().map_err(|_| invalid("probe schedule"))?;
    let feed: usize = feed.parse().map_err(|_| invalid("probe feed"))?;
    if schedule >= 6 {
        return Err(invalid("probe schedule bound"));
    }
    const PROBE: &[u8] = b"\x1b[?22t\x1b[>23t\x1b[22$t\x1b[22;1;9t\x1b[23;2;9t\x1b[20t\x1b[21t";
    const REVERSE_END: usize = b"\x1b[?22t\x1b[>23t\x1b[22$t".len();
    let first = super::ends(PROBE.len(), schedule, false)
        .iter()
        .position(|&end| end >= REVERSE_END)
        .ok_or_else(|| invalid("probe missing attribute reversal"))?;
    if feed < first {
        return Ok(false);
    }

    const DEFAULT_ATTRIBUTES: &str =
        "bold: false, italic: false, underline: None, inverse: false, dim: false, blink: false";
    let lanes = record[1]
        .as_object()
        .ok_or_else(|| invalid("snapshot shape"))?;
    let grid = lanes
        .get("grid")
        .and_then(|lane| lane.as_str())
        .ok_or_else(|| invalid("probe grid"))?;
    let (_, last_row) = grid
        .rsplit_once("], [TerminalCell {")
        .ok_or_else(|| invalid("probe last row"))?;
    if !grid.starts_with("(5, 6, [[") || last_row.matches(DEFAULT_ATTRIBUTES).count() != 6 {
        return Err(invalid("unexpected sealed probe geometry or style"));
    }
    Ok(true)
}

/// Stream exact canonical bytes, additionally validating per-record schema/keys.
/// At most two bounded JSON records and one small compressed fixture are held.
pub fn compare(fixture: &Path, actual: &Path) -> io::Result<()> {
    let expected = bounded_fixture(fixture)?;
    let actual_file = File::open(actual)?;
    if actual_file.metadata()?.len() > ACTUAL_COMPRESSED_LIMIT {
        return Err(invalid("actual compressed bound"));
    }
    let mut e = zstd::stream::read::Decoder::with_buffer(expected.as_slice())?.single_frame();
    let mut a = zstd::stream::read::Decoder::with_buffer(BufReader::new(
        actual_file.take(ACTUAL_COMPRESSED_LIMIT + 1),
    ))?
    .single_frame();
    e.window_log_max(23)?;
    a.window_log_max(23)?;
    let mut e = Records::new(BufReader::new(e));
    let mut a = Records::new(BufReader::new(a));
    a.max_record += COMPRESSION_BYTES + CANVAS_HEAD_BYTES;
    a.max_bytes += COMPRESSION_BYTES * PENDING_RECORDS as u64
        + CANVAS_HEAD_BYTES * VIEWPORT_CACHE_RECORDS as u64;
    let mut seen = BTreeSet::new();
    let mut rectangular_probes = 0;
    let mut pending = 0;
    let mut viewport_caches = 0;
    let mut sync_resets = 0;
    let mut screen_transfers = 0;
    let mut actual_bytes = 0u64;
    let mut actual_sha = Sha256::new();
    loop {
        match (e.next()?, a.next()?) {
            (None, None) => break,
            (Some(want), Some(got)) => {
                let mut record: serde_json::Value =
                    serde_json::from_slice(&want).map_err(|x| invalid(x.to_string()))?;
                let row = record
                    .as_array()
                    .filter(|x| x.len() == 2)
                    .ok_or_else(|| invalid("record shape"))?;
                let id = row[0].as_str().ok_or_else(|| invalid("record ID"))?;
                if !seen.insert(id.to_owned()) {
                    return Err(invalid("duplicate ID"));
                }
                let lanes = row[1]
                    .as_object()
                    .ok_or_else(|| invalid("snapshot shape"))?;
                if !lanes.keys().map(String::as_str).eq(LANES.iter().copied()) {
                    return Err(invalid("lane keys"));
                }
                rectangular_probes += usize::from(check_rectangular_probe(&record)?);
                let profile = super::super::replay_frame_debug::profile::model(
                    &mut record,
                    super::super::replay_frame_debug::profile::Corpus::Title,
                    super::ends,
                )?;
                sync_resets += profile.sync_reset;
                screen_transfers += profile.screen_transfer;
                let compression = model_pending_compression(&mut record)?;
                pending += usize::from(compression);
                let viewport_cache = model_viewport_cache_key(&mut record)?;
                viewport_caches += usize::from(viewport_cache);
                let predicted = if compression
                    || viewport_cache
                    || profile.sync_reset > 0
                    || profile.screen_transfer > 0
                {
                    let mut bytes =
                        serde_json::to_vec(&record).map_err(|e| invalid(e.to_string()))?;
                    bytes.push(b'\n');
                    bytes
                } else {
                    want
                };
                if predicted != got {
                    return Err(invalid(format!(
                        "record {} exact full-state mismatch",
                        e.count
                    )));
                }
                actual_bytes += predicted.len() as u64;
                actual_sha.update(&predicted);
            }
            _ => return Err(invalid("record count/order mismatch")),
        }
    }
    if rectangular_probes != 86 {
        return Err(invalid("unexpected number of rectangular probe records"));
    }
    if pending != PENDING_RECORDS
        || viewport_caches != VIEWPORT_CACHE_RECORDS
        || sync_resets != 80
        || screen_transfers != 536
    {
        return Err(invalid("unexpected number of current-profile records"));
    }
    let e = e.checked_finish()?.into_inner();
    let a = a
        .checked_finish_against(actual_bytes, &format!("{:x}", actual_sha.finalize()))?
        .into_inner();
    if !e.finish().fill_buf()?.is_empty() || !a.finish().fill_buf()?.is_empty() {
        return Err(invalid("trailing bytes or extra zstd frame"));
    }
    Ok(())
}
/// Replace only the original worker's external gzip subprocess with this writer.
/// JSONL emit_actual is unchanged; no production source guard belongs in replay.
pub fn write_actual(
    output: File,
    emit: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    let mut encoder = zstd::stream::write::Encoder::new(io::BufWriter::new(output), 9)?;
    encoder.window_log(23)?;
    encoder.include_checksum(true)?;
    emit(&mut encoder)?;
    let mut output = encoder.finish()?;
    output.flush()
}
#[cfg(test)]
mod tests {
    use super::*;
    fn encode(raw: &[u8], window: u32) -> Vec<u8> {
        let mut e = zstd::stream::write::Encoder::new(Vec::new(), 9).unwrap();
        e.window_log(window).unwrap();
        e.include_checksum(true).unwrap();
        e.write_all(raw).unwrap();
        e.finish().unwrap()
    }
    fn decode_small(bytes: &[u8]) -> io::Result<()> {
        let mut d = zstd::stream::read::Decoder::with_buffer(bytes)?.single_frame();
        d.window_log_max(23)?;
        let mut buf = [0; 16];
        while d.read(&mut buf)? != 0 {}
        if !d.finish().fill_buf()?.is_empty() {
            return Err(invalid("trailing"));
        }
        Ok(())
    }
    #[test]
    fn rejects_every_truncation_tail_frame_and_window() {
        let b = encode(b"one\n", 23);
        decode_small(&b).unwrap();
        for n in 0..b.len() {
            assert!(decode_small(&b[..n]).is_err());
        }
        for extra in [vec![0], encode(b"", 23), encode(b"two\n", 23)] {
            let mut v = b.clone();
            v.extend(extra);
            assert!(decode_small(&v).is_err());
        }
        assert!(decode_small(&encode(b"one\n", 24)).is_err());
    }
    #[test]
    fn records_limit_allocations_missing_lf_and_totals() {
        let huge = vec![b'x'; MAX_RECORD as usize + 1];
        assert!(Records::new(huge.as_slice()).next().is_err());
        assert!(Records::new(&b"x"[..]).next().is_err());
        let mut r = Records::new(&b"x\n"[..]);
        r.bytes = RAW_BYTES;
        assert!(r.next().is_err());
        let mut r = Records::new(&b"x\n"[..]);
        r.count = RECORDS;
        assert!(r.next().is_err());
        let mut r = Records::new(&b"x\n"[..]);
        assert_eq!(r.next().unwrap().unwrap(), b"x\n");
        assert!(r.next().unwrap().is_none());
        assert!(r.checked_finish().is_err());
    }
}

pub mod worker;
