//! Line-based interactive prompts.
//!
//! Every prompt reads a single line from an injected reader and writes the
//! question to an injected writer, so the prompts are unit-testable without a
//! terminal. An empty line or end-of-input returns the default; yes/no
//! confirmations for destructive steps default to "no".

use std::io::{BufRead, Write};

/// Read one answer line after printing `question`.
///
/// Returns `Ok(None)` on an empty line or end-of-input (the caller then uses
/// its default) and `Ok(Some(answer))` with the trimmed user input otherwise.
fn read_answer<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    question: &str,
    hint: &str,
) -> std::io::Result<Option<String>> {
    write!(writer, "{question} [{hint}]: ")?;
    writer.flush()?;
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None); // end of input
    }
    let answer = line.trim();
    if answer.is_empty() {
        return Ok(None); // empty line
    }
    Ok(Some(answer.to_owned()))
}

/// Ask a yes/no question, returning `default` on an empty line or EOF.
///
/// Unrecognized answers are rejected with a hint and the question is repeated;
/// a following EOF still resolves to the default, so piped input always
/// terminates.
pub fn confirm_with_default<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    question: &str,
    default: bool,
) -> std::io::Result<bool> {
    let hint = if default { "Y/n" } else { "y/N" };
    loop {
        match read_answer(reader, writer, question, hint)? {
            None => return Ok(default),
            Some(answer) => match answer.to_ascii_lowercase().as_str() {
                "y" | "yes" => return Ok(true),
                "n" | "no" => return Ok(false),
                _ => writeln!(writer, "Please answer 'yes' or 'no'.")?,
            },
        }
    }
}

/// Confirm a destructive action; defaults to "no" on an empty line or EOF.
pub fn confirm<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    question: &str,
) -> std::io::Result<bool> {
    confirm_with_default(reader, writer, question, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_confirm(input: &[u8], default: bool) -> bool {
        let mut reader = input;
        let mut output = Vec::new();
        confirm_with_default(&mut reader, &mut output, "Continue?", default)
            .expect("prompt must not fail")
    }

    #[test]
    fn empty_line_returns_default() {
        assert!(run_confirm(b"\n", true));
        assert!(!run_confirm(b"\n", false));
    }

    #[test]
    fn eof_returns_default() {
        assert!(run_confirm(b"", true));
        assert!(!run_confirm(b"", false));
    }

    #[test]
    fn yes_answers_are_accepted() {
        assert!(run_confirm(b"yes\n", false));
        assert!(run_confirm(b"y\n", false));
        assert!(run_confirm(b"YES\n", false));
        assert!(run_confirm(b"  yes  \n", false));
    }

    #[test]
    fn no_answers_are_accepted() {
        assert!(!run_confirm(b"no\n", true));
        assert!(!run_confirm(b"n\n", true));
        assert!(!run_confirm(b"NO\n", true));
    }

    #[test]
    fn invalid_answer_reprompts_and_eof_uses_default() {
        // "maybe" is not a yes/no answer; the question is repeated and the
        // following EOF resolves to the default.
        assert!(run_confirm(b"maybe\n", true));
        assert!(!run_confirm(b"maybe\n", false));
    }

    #[test]
    fn invalid_answer_then_valid_answer() {
        let mut reader = &b"maybe\nyes\n"[..];
        let mut output = Vec::new();
        let answer =
            confirm_with_default(&mut reader, &mut output, "Continue?", false).expect("prompt");
        assert!(answer);
        let printed = String::from_utf8(output).expect("utf8");
        assert!(
            printed.contains("Please answer 'yes' or 'no'."),
            "{printed}"
        );
    }

    #[test]
    fn confirm_defaults_to_no() {
        let mut reader = &b"\n"[..];
        let mut output = Vec::new();
        assert!(!confirm(&mut reader, &mut output, "Delete?").expect("prompt"));

        let mut reader = &b""[..];
        let mut output = Vec::new();
        assert!(!confirm(&mut reader, &mut output, "Delete?").expect("prompt"));
    }

    #[test]
    fn question_and_hint_are_written() {
        let mut reader = &b"yes\n"[..];
        let mut output = Vec::new();
        confirm_with_default(&mut reader, &mut output, "Rename it?", true).expect("prompt");
        let printed = String::from_utf8(output).expect("utf8");
        assert!(printed.contains("Rename it? [Y/n]: "), "{printed}");

        let mut reader = &b"no\n"[..];
        let mut output = Vec::new();
        confirm(&mut reader, &mut output, "Delete it?").expect("prompt");
        let printed = String::from_utf8(output).expect("utf8");
        assert!(printed.contains("Delete it? [y/N]: "), "{printed}");
    }
}
