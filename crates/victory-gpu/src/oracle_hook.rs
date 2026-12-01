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

/// Whether a recording is under way: asked once, then a load.
pub(crate) fn on() -> bool {
    recording().is_some()
}

/// One call from the title, with its words.
pub(crate) fn record(name: &str, result: i64, words: &[u64]) {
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
