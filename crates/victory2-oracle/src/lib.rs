//! What a title asked of the layer, written down, and the comparison of two such
//! recordings — the test a second implementation of the layer is held to.
//!
//! A recording is a sequence of calls: an identifier for the function, its
//! arguments as words, and its result. Two recordings of the same title doing the
//! same thing must be the same sequence; the first place they are not is the place
//! the second implementation behaves differently from the first.
//!
//! Deliberately small and dependency-free: a recording is not an interface, it is
//! evidence, and it must stay readable by any build of ours and by a person.
//!
//! Line format, one call a line, fields separated by a space:
//!
//! ```text
//! <name> <result> [<word> <word> ...]
//! ```
//!
//! `name` is the function the title called, `result` what it returned, and the words
//! are its arguments as 64-bit hex. A line beginning with `#` is a note.

use std::fmt::Write as _;
use std::io::Write as _;

/// One recorded call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// The function the title called.
    pub name: String,
    /// What it returned.
    pub result: i64,
    /// Its arguments, as words.
    pub words: Vec<u64>,
}

impl Call {
    /// A call, from parts.
    pub fn new(name: impl Into<String>, result: i64, words: &[u64]) -> Self {
        Self { name: name.into(), result, words: words.to_vec() }
    }

    /// The line this call is written as.
    pub fn line(&self) -> String {
        let mut out = String::with_capacity(32 + self.words.len() * 17);
        let _ = write!(out, "{} {}", self.name, self.result);
        for word in &self.words {
            let _ = write!(out, " {word:016x}");
        }
        out
    }

    /// The call a line was written as, if it is one.
    pub fn parse(line: &str) -> Option<Self> {
        let mut parts = line.split_whitespace();
        let name = parts.next()?.to_string();
        if name.starts_with('#') {
            return None;
        }
        let result = parts.next()?.parse().ok()?;
        let words = parts.map(|word| u64::from_str_radix(word, 16)).collect::<Result<_, _>>().ok()?;
        Some(Self { name, result, words })
    }
}

/// A recording being written.
pub struct Recording {
    file: std::io::BufWriter<std::fs::File>,
    calls: u64,
}

impl Recording {
    /// Start a recording in `path`, with `note` written first so that a recording found
    /// later says what it is.
    pub fn create(path: impl AsRef<std::path::Path>, note: &str) -> std::io::Result<Self> {
        let file = std::fs::File::create(path)?;
        let mut recording = Self { file: std::io::BufWriter::new(file), calls: 0 };
        writeln!(recording.file, "# {note}")?;
        Ok(recording)
    }

    /// Write one call.
    pub fn call(&mut self, call: &Call) -> std::io::Result<()> {
        self.calls += 1;
        writeln!(self.file, "{}", call.line())
    }

    /// How many calls were written.
    pub fn calls(&self) -> u64 {
        self.calls
    }

    /// Finish, so that what is on disk is complete.
    pub fn finish(mut self) -> std::io::Result<u64> {
        self.file.flush()?;
        Ok(self.calls)
    }
}

/// Where two recordings first disagree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Difference {
    /// The call's position in the sequence, from zero.
    pub at: usize,
    /// What the first recording had there, if anything.
    pub left: Option<Call>,
    /// What the second had there, if anything.
    pub right: Option<Call>,
}

impl std::fmt::Display for Difference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let show = |call: &Option<Call>| match call {
            Some(call) => call.line(),
            None => "(nothing)".to_string(),
        };
        write!(f, "call {}: left {} right {}", self.at, show(&self.left), show(&self.right))
    }
}

/// The first place two recordings disagree, `None` when they are the same throughout.
pub fn compare(left: &[Call], right: &[Call]) -> Option<Difference> {
    for (at, (left, right)) in left.iter().zip(right).enumerate() {
        if left != right {
            return Some(Difference { at, left: Some(left.clone()), right: Some(right.clone()) });
        }
    }
    if left.len() == right.len() {
        return None;
    }
    let at = left.len().min(right.len());
    Some(Difference { at, left: left.get(at).cloned(), right: right.get(at).cloned() })
}

/// Read a recording.
pub fn read(text: &str) -> Vec<Call> {
    text.lines().filter_map(Call::parse).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_survives_being_written_and_read() {
        let call = Call::new("CreateCommittedResource", -1, &[1, 0xdead_beef, u64::MAX]);
        let line = call.line();
        assert_eq!(Call::parse(&line), Some(call));
    }

    #[test]
    fn a_note_is_not_a_call() {
        assert_eq!(Call::parse("# a note about the run"), None);
        assert_eq!(Call::parse(""), None);
    }

    #[test]
    fn the_same_sequence_has_no_difference() {
        let one = vec![Call::new("A", 0, &[1]), Call::new("B", 7, &[])];
        assert_eq!(compare(&one, &one), None);
    }

    #[test]
    fn the_first_difference_is_named() {
        let left = vec![Call::new("A", 0, &[1]), Call::new("B", 7, &[])];
        let right = vec![Call::new("A", 0, &[1]), Call::new("B", 8, &[])];
        let difference = compare(&left, &right).expect("they differ");
        assert_eq!(difference.at, 1);
        assert_eq!(difference.left.expect("left").result, 7);
        assert_eq!(difference.right.expect("right").result, 8);
    }

    #[test]
    fn a_shorter_recording_differs_at_its_end() {
        let left = vec![Call::new("A", 0, &[])];
        let right = vec![Call::new("A", 0, &[]), Call::new("B", 0, &[])];
        let difference = compare(&left, &right).expect("they differ");
        assert_eq!(difference.at, 1);
        assert_eq!(difference.left, None);
        assert!(difference.right.is_some());
    }

    #[test]
    fn a_recording_is_written_and_read_back() {
        let path = std::env::temp_dir().join("victory2-oracle-test.trace");
        let mut recording = Recording::create(&path, "a test").expect("create");
        recording.call(&Call::new("First", 1, &[2])).expect("write");
        recording.call(&Call::new("Second", 3, &[])).expect("write");
        assert_eq!(recording.finish().expect("finish"), 2);
        let text = std::fs::read_to_string(&path).expect("read");
        let calls = read(&text);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], Call::new("First", 1, &[2]));
        let _ = std::fs::remove_file(&path);
    }
}
