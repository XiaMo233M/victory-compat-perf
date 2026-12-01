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

/// What the first line of a recording says it is.
const NOTE: &str = "what the title asked of the layer, recorded before it was done";

/// Whether the run asked for a trace at all: asked once, then a load. Every run but the
/// few that record one must pay nothing for the hook, so this is asked before any lock.
static ASKED: OnceLock<bool> = OnceLock::new();

fn asked() -> bool {
    *ASKED.get_or_init(|| std::env::var_os("VICTORY2_TRACE").is_some())
}

/// A recording, the frame it is on and the frames it wants: all of what the hook
/// remembers, so that a test can own one instead of asking a process environment.
struct Hook {
    /// Where the recording goes; `None` when no trace was asked for.
    path: Option<std::path::PathBuf>,
    /// `VICTORY2_TRACE_FRAMES`, or `None` when the whole run is wanted.
    window: Option<(u64, u64)>,
    /// The present under way, numbered from one. The window counts presents, not the
    /// title's frame number, which is not promised to move one at a time.
    frame: u64,
    /// The file, made when the first call the window wants is written, so that a run
    /// which records nothing leaves no file behind.
    recording: Option<Recording>,
    /// How many calls were written, said out loud when the window closes.
    calls: u64,
}

impl Hook {
    /// A hook for one process, as the environment describes it.
    fn from_env() -> Self {
        let path = std::env::var_os("VICTORY2_TRACE").map(std::path::PathBuf::from);
        let window = std::env::var("VICTORY2_TRACE_FRAMES")
            .ok()
            .and_then(|text| parse_window(&text));
        Self { path, window, frame: 0, recording: None, calls: 0 }
    }

    /// Whether the frame under way is one the window asks for.
    fn wants(&self) -> bool {
        match self.window {
            None => true,
            Some((first, last)) => (first..=last).contains(&self.frame),
        }
    }

    /// One call from the title, with its words.
    fn record(&mut self, name: &str, result: i64, words: &[u64]) {
        if !self.wants() {
            return;
        }
        if self.recording.is_none() {
            let Some(path) = self.path.take() else {
                return;
            };
            match Recording::create(&path, NOTE) {
                Ok(recording) => self.recording = Some(recording),
                Err(error) => {
                    tracing::warn!(%error, path = ?path, "the trace could not be started");
                    return;
                }
            }
        }
        let Some(recording) = self.recording.as_mut() else {
            return;
        };
        let call = victory2_oracle::Call::new(name, result, words);
        match recording.call(&call) {
            Ok(()) => self.calls += 1,
            Err(error) => tracing::warn!(%error, "a call could not be written"),
        }
    }

    /// Note that a present began: one frame more, and the window's end closes the file.
    fn at_frame(&mut self) {
        self.frame += 1;
        if let Some((_, last)) = self.window {
            if self.frame > last {
                self.close();
            }
        }
    }

    /// Finish the recording, so that what it wrote is on the disk.
    ///
    /// This is not tidiness: `Recording` writes through a buffer of a few kilobytes, and a
    /// trace run is ended by killing it, not by finishing it. A window of four frames in a
    /// loading screen is twenty-six calls — well under the buffer — so without this the
    /// whole recording stays in memory and the file is left empty. That is the bug this
    /// close fixes: `300-303` recorded nothing at all while the same binary recorded
    /// 547,746 calls unwindowed.
    fn close(&mut self) {
        let Some(recording) = self.recording.take() else {
            return;
        };
        match recording.finish() {
            Ok(calls) => tracing::info!(calls, "the trace's window is closed and on the disk"),
            Err(error) => {
                tracing::warn!(%error, calls = self.calls, "the trace could not be finished")
            }
        }
    }
}

/// The frame counter, the window and the file, made once per process.
static HOOK: OnceLock<std::sync::Mutex<Hook>> = OnceLock::new();

fn hook() -> &'static std::sync::Mutex<Hook> {
    HOOK.get_or_init(|| std::sync::Mutex::new(Hook::from_env()))
}

/// Note the frame a present begins, so that the window is about this frame.
pub(crate) fn at_frame(_frame: u64) {
    if !asked() {
        return;
    }
    hook().lock().unwrap_or_else(|e| e.into_inner()).at_frame();
}

/// One call from the title, with its words.
pub(crate) fn record(name: &str, result: i64, words: &[u64]) {
    if !asked() {
        return;
    }
    hook().lock().unwrap_or_else(|e| e.into_inner()).record(name, result, words);
}

/// `<first>-<last>`, or nothing when the text is not that. Pure, so that it can be tested
/// without a process environment — the reason a run recorded nothing is not to be guessed at.
fn parse_window(text: &str) -> Option<(u64, u64)> {
    let (first, last) = text.split_once('-')?;
    let (first, last) = (first.trim().parse().ok()?, last.trim().parse().ok()?);
    (first <= last).then_some((first, last))
}

#[cfg(test)]
mod window_tests {
    use super::{parse_window, Hook};

    /// A path of this test's own, so that a test run cannot collide with another.
    fn temp(name: &str) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!("victory2-oracle-{}-{name}.trace", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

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

    /// The bug in `docs/victory2/state.md`: `VICTORY2_TRACE_FRAMES=300-303` recorded
    /// nothing. The frames were numbered and compared correctly; what was missing was the
    /// buffer being closed, so the file was left empty. This test fails without `close()`
    /// on the frame after the window's last.
    #[test]
    fn a_window_is_on_the_disk_when_its_last_frame_has_gone_by() {
        let path = temp("window-on-disk");
        let mut hook = Hook {
            path: Some(path.clone()),
            window: Some((2, 3)),
            frame: 0,
            recording: None,
            calls: 0,
        };
        for frame in 1..=5u64 {
            hook.at_frame();
            hook.record("draw", 0, &[frame]);
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => panic!("the window wrote nothing to the disk: {error}"),
        };
        assert!(text.contains("draw 0 0000000000000002"), "frame 2 is missing: {text:?}");
        assert!(text.contains("draw 0 0000000000000003"), "frame 3 is missing: {text:?}");
        for outside in [1u64, 4, 5] {
            assert!(
                !text.contains(&format!("draw 0 {outside:016x}")),
                "frame {outside} is outside 2-3 and must not be recorded: {text:?}"
            );
        }
        assert_eq!(hook.calls, 2, "only the two frames of the window are recorded");
        assert!(hook.recording.is_none(), "the file is finished once the window is over");
        let _ = std::fs::remove_file(&path);
    }

    /// A run that asked for no trace writes nothing, and one that asked for a window
    /// outside the frames it reaches leaves no file at all (the file is made by the
    /// first call the window wants, not at startup).
    #[test]
    fn nothing_is_written_when_no_path_is_named() {
        let path = temp("no-path");
        let mut hook = Hook { path: None, window: None, frame: 0, recording: None, calls: 0 };
        hook.at_frame();
        hook.record("present", 0, &[]);
        assert_eq!(hook.calls, 0);
        assert!(!path.exists());
    }

    /// A window that the run never reaches leaves no empty file lying about.
    #[test]
    fn a_window_that_is_never_reached_writes_no_file() {
        let path = temp("never-reached");
        let mut hook = Hook {
            path: Some(path.clone()),
            window: Some((300, 303)),
            frame: 0,
            recording: None,
            calls: 0,
        };
        for _ in 1..=10u64 {
            hook.at_frame();
            hook.record("dispatch", 0, &[]);
        }
        assert!(!path.exists(), "a window no call reached must not leave a file");
    }
}
