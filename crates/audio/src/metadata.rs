//! Tag and duration scanning for playlist rows, on background threads.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use eleven_core::EntryId;
use eleven_core::format::single_line;
use lofty::prelude::{Accessor, AudioFile, TaggedFileExt};

use crate::decoder::Decoder;
use crate::engine::Notify;

/// What the playlist needs to know about a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TagInfo {
    /// Track title.
    pub title: Option<String>,
    /// Track artist.
    pub artist: Option<String>,
    /// Album name.
    pub album: Option<String>,
    /// Playing time.
    pub duration: Option<Duration>,
}

/// A tag value fit for one-line displays, or `None` if it is missing or blank.
fn non_empty(s: Option<std::borrow::Cow<'_, str>>) -> Option<String> {
    single_line(&s?)
}

/// Reads tags with lofty, falling back to probing the file with symphonia for the duration.
/// Returns `None` if the file is unreadable by both.
#[must_use]
pub fn read_tags(path: &Path) -> Option<TagInfo> {
    match lofty::read_from_path(path) {
        Ok(tagged) => {
            let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
            let duration = Some(tagged.properties().duration()).filter(|d| !d.is_zero());
            let mut info = TagInfo {
                title: tag.and_then(|t| non_empty(t.title())),
                artist: tag.and_then(|t| non_empty(t.artist())),
                album: tag.and_then(|t| non_empty(t.album())),
                duration,
            };
            if info.duration.is_none() {
                info.duration = Decoder::open_file(path)
                    .ok()
                    .and_then(|d| d.info().duration);
            }
            Some(info)
        }
        Err(_) => Decoder::open_file(path).ok().map(|d| TagInfo {
            duration: d.info().duration,
            ..TagInfo::default()
        }),
    }
}

/// Reads one file's tags with `read`. A panic in a tag parser (lofty is not panic-free on
/// malformed files) gives empty tags instead of ending the worker thread, which would lose
/// this request and, once every worker had died, all later ones. See `AGENTS.md`.
fn scan(read: fn(&Path) -> Option<TagInfo>, path: &Path) -> TagInfo {
    std::panic::catch_unwind(|| read(path))
        .unwrap_or_else(|_| {
            log::warn!("reading tags crashed on {}", path.display());
            None
        })
        .unwrap_or_default()
}

/// A pool of threads that read tags for playlist entries.
pub struct MetadataScanner {
    requests: Sender<(EntryId, PathBuf)>,
    results: Receiver<(EntryId, TagInfo)>,
}

impl std::fmt::Debug for MetadataScanner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetadataScanner")
            .field("queued", &self.requests.len())
            .finish()
    }
}

impl MetadataScanner {
    /// Starts `workers` scanning threads. `notify` is called after each result.
    #[must_use]
    pub fn new(workers: usize, notify: &Notify) -> Self {
        Self::with_reader(workers, notify, read_tags)
    }

    /// Like [`MetadataScanner::new`], reading each file with `read`.
    fn with_reader(workers: usize, notify: &Notify, read: fn(&Path) -> Option<TagInfo>) -> Self {
        let (req_tx, req_rx) = crossbeam_channel::unbounded::<(EntryId, PathBuf)>();
        let (res_tx, res_rx) = crossbeam_channel::unbounded();
        for i in 0..workers.max(1) {
            let rx = req_rx.clone();
            let tx = res_tx.clone();
            let notify = std::sync::Arc::clone(notify);
            let _ = std::thread::Builder::new()
                .name(format!("eleven-tags-{i}"))
                .spawn(move || {
                    for (id, path) in rx {
                        let info = scan(read, &path);
                        if tx.send((id, info)).is_err() {
                            break;
                        }
                        notify();
                    }
                });
        }
        Self {
            requests: req_tx,
            results: res_rx,
        }
    }

    /// Queues a file for scanning.
    pub fn request(&self, id: EntryId, path: PathBuf) {
        let _ = self.requests.send((id, path));
    }

    /// Takes all finished results.
    #[must_use]
    pub fn poll(&self) -> Vec<(EntryId, TagInfo)> {
        self.results.try_iter().collect()
    }

    /// Waits up to `timeout` for one result (for tests).
    #[must_use]
    pub fn wait(&self, timeout: Duration) -> Option<(EntryId, TagInfo)> {
        self.results.recv_timeout(timeout).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eleven_core::{Location, Playlist};

    fn crashes_on_bad(path: &Path) -> Option<TagInfo> {
        assert!(!path.ends_with("bad.mp3"), "simulated parser crash");
        Some(TagInfo {
            title: Some("Fine".into()),
            ..TagInfo::default()
        })
    }

    #[test]
    fn tag_values_are_single_lines() {
        assert_eq!(
            non_empty(Some("Multi\nline\tcomment ".into())).as_deref(),
            Some("Multi line comment")
        );
        assert_eq!(non_empty(Some(" \r\n".into())), None);
        assert_eq!(non_empty(None), None);
    }

    #[test]
    fn a_crashing_tag_parser_does_not_stop_the_scanner() {
        let notify: Notify = std::sync::Arc::new(|| {});
        // One worker: if the crash ended it, the second request would never be answered.
        let scanner = MetadataScanner::with_reader(1, &notify, crashes_on_bad);
        let mut playlist = Playlist::new();
        let bad = playlist.push(Location::File("bad.mp3".into()));
        let good = playlist.push(Location::File("good.mp3".into()));
        scanner.request(bad, "bad.mp3".into());
        scanner.request(good, "good.mp3".into());
        let timeout = Duration::from_secs(10);
        assert_eq!(scanner.wait(timeout), Some((bad, TagInfo::default())));
        let (id, info) = scanner.wait(timeout).expect("the worker survived");
        assert_eq!(id, good);
        assert_eq!(info.title.as_deref(), Some("Fine"));
    }
}
