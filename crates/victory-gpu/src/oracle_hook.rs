//! Recording what the title asks of this layer, so that a second implementation of
//! it has something to be equal to (`docs/victory2/design.md`, stage S0).
//!
//! Off unless `VICTORY2_TRACE` names a file. The recording is written by
//! `victory2-oracle`, which knows nothing of this crate: this module only decides
//! *what* is a call and what its words are. A title's call is recorded before it is
//! carried out, so a trace is the sequence of requests rather than of results.
//!
//! The hook costs a relaxed load and a branch when off, and one line of text when on.

use std::sync::OnceLock;

use victory2_oracle::Recording;

/// The recording under way, if the run asked for one.
static RECORDING: OnceLock<Option<std::sync::Mutex<Recording>>> = OnceLock::new();

fn recording() -> Option<&'static std::sync::Mutex<Recording>> {
    RECORDING
        .get_or_init(|| {
            let path = std::env::var_os("VICTORY2_TRACE")?;
            match Recording::create(&path, "what the title asked of the layer, recorded before it was done") {
                Ok(recording) => Some(std::sync::Mutex::new(recording)),
                Err(error) => {
                    tracing::warn!(%error, path = ?path, "the trace could not be started");
                    None
                }
            }
        })
        .as_ref()
}

/// The frame the title is on, told by the present it made.
static FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The frames to record, `VICTORY2_TRACE_FRAMES=<first>-<last>`: a whole run is far too
/// much to write (156 MB in 95 seconds), and a comparison needs a window, not a film.
fn window() -> Option<(u64, u64)> {
    static WINDOW: OnceLock<Option<(u64, u64)>> = OnceLock::new();
    *WINDOW.get_or_init(|| parse_window(&std::env::var("VICTORY2_TRACE_FRAMES").ok()?))
}

/// `<first>-<last>`, or nothing when the text is not that. Pure, so that it can be tested
/// without a process environment — the reason a run recorded nothing is not to be guessed at.
fn parse_window(text: &str) -> Option<(u64, u64)> {
    let (first, last) = text.split_once('-')?;
    let (first, last) = (first.trim().parse().ok()?, last.trim().parse().ok()?);
    (first <= last).then_some((first, last))
}

/// Note the frame a present begins, so that the window is about this frame.
pub(crate) fn at_frame(_frame: u64) {
    // (Our own count, not the title's: the boundary is ours to number, and a title's frame number
    // is not promised to move one at a time.)
    FRAME.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the frame under way is one the window asks for.
fn in_window() -> bool {
    match window() {
        None => true,
        Some((first, last)) => {
            let frame = FRAME.load(std::sync::atomic::Ordering::Relaxed);
            (first..=last).contains(&frame)
        }
    }
}

/// Whether a recording is under way: asked once, then a load.
pub(crate) fn on() -> bool {
    recording().is_some()
}

/// One call from the title, with its words.
pub(crate) fn record(name: &str, result: i64, words: &[u64]) {
    if !in_window() {
        return;
    }
    let Some(recording) = recording() else {
        return;
    };
    let call = victory2_oracle::Call::new(name, result, words);
    if let Err(error) = recording.lock().unwrap_or_else(|e| e.into_inner()).call(&call) {
        tracing::warn!(%error, "a call could not be written");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn off_when_no_path_is_named() {
        // (The variable is not set in a test run: the hook must cost nothing then.)
        assert!(!super::on() || std::env::var_os("VICTORY2_TRACE").is_some());
    }
}

#[cfg(test)]
mod window_tests {
    use super::parse_window;

    #[test]
    fn a_window_is_two_numbers() {
        assert_eq!(parse_window("300-303"), Some((300, 303)));
        assert_eq!(parse_window("0-999999"), Some((0, 999_999)));
        assert_eq!(parse_window(" 7 - 9 "), Some((7, 9)));
    }

    #[test]
    fn text_that_is_not_a_window_is_none() {
        assert_eq!(parse_window("300"), None);
        assert_eq!(parse_window("a-b"), None);
        assert_eq!(parse_window("9-7"), None);
    }
}
