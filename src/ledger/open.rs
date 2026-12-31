//! Disposable input to the ordinary fold. Bump VERSION if the decoder or the
//! rules for which histories can affect an open promise change.
use super::*;
use crate::state::Fold;
use std::collections::HashSet;
use std::ops::Range;

const MAGIC: &[u8] = b"pinki-open\0";
const VERSION: u8 = 1;

// The published copy needs the complete signature and a version byte.
// At the temporary name, a writer can die before the header is complete.
// Accept any prefix of the signature there, including an empty regular file.
fn existing_copy(path: &Path, temporary: bool) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Ok(meta) if meta.is_file() => {
            let mut header = [0; MAGIC.len() + 1];
            let len = if temporary {
                meta.len().min(header.len() as u64) as usize
            } else {
                header.len()
            };
            File::open(path)?.read_exact(&mut header[..len])?;
            let signature_len = len.min(MAGIC.len());
            if header[..signature_len] == MAGIC[..signature_len] {
                return Ok(true);
            }
        }
        _ => {}
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

// Length frames the two inputs. Include every byte, even blank or torn lines.
fn digest(before: &[u8], append: &[u8], payload: &[u8]) -> blake3::Hash {
    blake3::Hasher::new()
        .update(&[VERSION])
        .update(&((before.len() + append.len()) as u64).to_le_bytes())
        .update(before)
        .update(append)
        .update(payload)
        .finalize()
}

fn copy_path(path: &Path) -> io::Result<PathBuf> {
    Ok(path.canonicalize()?.with_added_extension("open"))
}

pub(super) fn load(
    path: &Path,
    bytes: &[u8],
    warnings: &mut dyn Write,
) -> Option<(Vec<Event>, usize)> {
    let copy = copy_path(path).ok()?;
    let meta = fs::symlink_metadata(&copy).ok()?;
    // Don't open a pipe or allocate for an implausibly large damaged file.
    if !meta.is_file() || meta.len() > (bytes.len() as u64).saturating_mul(2).saturating_add(128) {
        return None;
    }
    let data = fs::read(copy).ok()?;
    let (hash, payload) = data
        .strip_prefix(MAGIC)?
        .strip_prefix(&[VERSION])?
        .split_at_checked(32)?;
    if digest(bytes, &[], payload).as_bytes() != hash {
        return None;
    }
    let mut lines = std::str::from_utf8(payload).ok()?.lines();
    let (count, issues): (usize, Vec<Issue>) = serde_json::from_str(lines.next()?).ok()?;
    let events = lines
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()
        .ok()?;
    for issue in issues {
        issue.warn(path, warnings);
    }
    Some((events, count))
}

#[derive(Default)]
pub(super) struct Source {
    pub bytes: Vec<u8>,
    pub ranges: Vec<Range<usize>>,
    pub issues: Vec<Issue>,
}

impl Source {
    pub fn save(
        &self,
        path: &Path,
        append: &[u8],
        last: &[u8],
        events: &[Event],
        folded: &Fold<'_>,
    ) -> io::Result<()> {
        // Time changes detached to overdue, never open to terminal. Keep
        // every event of every ancestor, including corrections and ties.
        let mut keep = HashSet::new();
        for view in folded.iter().filter(|v| v.state.is_open()) {
            let mut next = Some(view);
            while let Some(v) = next {
                if !keep.insert(v.id()) {
                    break;
                }
                next = v.record.on.as_deref().and_then(|id| folded.get(id));
            }
        }
        let mut payload = serde_json::to_vec(&(folded.len(), &self.issues))?;
        payload.push(b'\n');
        let lines = self
            .ranges
            .iter()
            .map(|r| &self.bytes[r.clone()])
            .chain([last]);
        for (event, line) in events.iter().zip(lines) {
            if keep.contains(event.subject()) && event.body != EventBody::Unknown {
                // Preserve the exact input, including opaque numeric metadata.
                payload.extend_from_slice(line);
                payload.push(b'\n');
            }
        }
        let hash = digest(&self.bytes, append, &payload);
        let copy = copy_path(path)?;
        // The ledger lock serializes refreshes, even after a writer dies.
        let tmp = copy.with_added_extension("tmp");
        if existing_copy(&tmp, true)? {
            fs::remove_file(&tmp)?;
        }
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp)?;
        let result = (|| {
            file.write_all(&[MAGIC, &[VERSION]].concat())?;
            file.write_all(hash.as_bytes())?;
            file.write_all(&payload)?;
            drop(file);
            existing_copy(&copy, false)?;
            fs::rename(&tmp, copy)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}
