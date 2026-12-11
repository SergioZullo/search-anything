//! Lines of input with a limit: a line longer than the limit is skipped to its end without being kept.

use std::io::BufRead;

/// The longest request or command line: 1 MB.
pub const MAX_LINE: usize = 1 << 20;

/// What one read of a line found.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    /// The end of the input.
    End,
    /// A line, without its newline.
    Text(String),
    /// A line longer than the limit; it was read to its end and dropped. `head` is its first `HEAD` bytes (as text, so
    /// that a request's `"id"` can still be told).
    TooLong {
        /// The start of the line.
        head: String,
    },
}

/// How much of the start of a line that is too long is kept for a look.
pub const HEAD: usize = 4096;

/// Reads one line of at most `limit` bytes. Text that isn't UTF-8 is read as far as it can be (lossily).
pub fn read_line<R: BufRead + ?Sized>(input: &mut R, limit: usize) -> std::io::Result<Line> {
    let mut kept: Vec<u8> = Vec::new();
    let mut head: Vec<u8> = Vec::new();
    let mut too_long = false;
    let mut any = false;
    loop {
        let (used, done) = {
            let available = match input.fill_buf() {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if available.is_empty() {
                break;
            }
            any = true;
            let newline = available.iter().position(|b| *b == b'\n');
            let chunk = &available[..newline.unwrap_or(available.len())];
            if head.len() < HEAD {
                let room = HEAD - head.len();
                head.extend_from_slice(&chunk[..chunk.len().min(room)]);
            }
            if !too_long {
                // One byte more is allowed while reading: a line of exactly `limit` bytes ends in a carriage return
                // that is not part of it. `finish` takes it off and looks again.
                if kept.len() + chunk.len() > limit.saturating_add(1) {
                    too_long = true;
                    kept = Vec::new();
                } else {
                    kept.extend_from_slice(chunk);
                }
            }
            (
                newline.map_or(available.len(), |n| n + 1),
                newline.is_some(),
            )
        };
        input.consume(used);
        if done {
            return Ok(finish(kept, too_long, limit, &head));
        }
    }
    if !any {
        return Ok(Line::End);
    }
    Ok(finish(kept, too_long, limit, &head))
}

fn finish(mut kept: Vec<u8>, mut too_long: bool, limit: usize, head: &[u8]) -> Line {
    if kept.last() == Some(&b'\r') {
        kept.pop();
    }
    too_long |= kept.len() > limit;
    if too_long {
        return Line::TooLong {
            head: String::from_utf8_lossy(head).into_owned(),
        };
    }
    Line::Text(String::from_utf8_lossy(&kept).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn a_long_line_is_skipped_to_its_end_and_the_next_one_is_read() {
        let mut data = vec![b'x'; 100];
        data.push(b'\n');
        data.extend_from_slice(b"next\n");
        let mut input = Cursor::new(data);
        assert!(matches!(
            read_line(&mut input, 10).unwrap(),
            Line::TooLong { .. }
        ));
        assert_eq!(
            read_line(&mut input, 10).unwrap(),
            Line::Text("next".into())
        );
        assert_eq!(read_line(&mut input, 10).unwrap(), Line::End);
    }

    #[test]
    fn a_line_at_the_limit_is_kept_and_one_without_a_newline_at_the_end_too() {
        let mut input = Cursor::new(b"0123456789\nabc".to_vec());
        assert_eq!(
            read_line(&mut input, 10).unwrap(),
            Line::Text("0123456789".into())
        );
        assert_eq!(read_line(&mut input, 10).unwrap(), Line::Text("abc".into()));
    }

    #[test]
    fn a_long_line_is_not_kept_in_memory_while_it_is_skipped() {
        // A small buffer: the line goes by in pieces and nothing grows past the limit.
        let data = vec![b'y'; 5_000_000];
        let mut input = std::io::BufReader::with_capacity(4096, Cursor::new(data));
        assert!(matches!(
            read_line(&mut input, 1000).unwrap(),
            Line::TooLong { .. }
        ));
        assert_eq!(read_line(&mut input, 1000).unwrap(), Line::End);
    }

    #[test]
    fn a_line_that_ends_in_crlf_counts_without_the_carriage_return() {
        let mut input = Cursor::new(b"0123456789\r\nabc\r\n0123456789a\r\nlast".to_vec());
        assert_eq!(
            read_line(&mut input, 10).unwrap(),
            Line::Text("0123456789".into())
        );
        assert_eq!(read_line(&mut input, 10).unwrap(), Line::Text("abc".into()));
        assert!(matches!(
            read_line(&mut input, 10).unwrap(),
            Line::TooLong { .. }
        ));
        assert_eq!(
            read_line(&mut input, 10).unwrap(),
            Line::Text("last".into())
        );
    }

    #[test]
    fn a_carriage_return_and_its_newline_in_different_reads_are_one_line_end() {
        let mut input =
            std::io::BufReader::with_capacity(11, Cursor::new(b"0123456789\r\nnext\n".to_vec()));
        assert_eq!(
            read_line(&mut input, 10).unwrap(),
            Line::Text("0123456789".into())
        );
        assert_eq!(
            read_line(&mut input, 10).unwrap(),
            Line::Text("next".into())
        );
    }

    #[test]
    fn a_multibyte_character_is_counted_in_bytes_at_the_limit() {
        // 7 letters and a 3-byte character: 10 bytes, kept whole.
        let mut input = Cursor::new(
            "1234567\u{20ac}\n12345678\u{20ac}\nnext\n"
                .as_bytes()
                .to_vec(),
        );
        assert_eq!(
            read_line(&mut input, 10).unwrap(),
            Line::Text("1234567\u{20ac}".into())
        );
        // 8 letters and the same character: 11 bytes, too long, and the line after it is read whole.
        assert!(matches!(
            read_line(&mut input, 10).unwrap(),
            Line::TooLong { .. }
        ));
        assert_eq!(
            read_line(&mut input, 10).unwrap(),
            Line::Text("next".into())
        );
    }

    #[test]
    fn a_character_cut_by_the_buffer_edge_is_still_whole_in_the_line() {
        let mut input = std::io::BufReader::with_capacity(
            8,
            Cursor::new("1234567\u{20ac}\nx\n".as_bytes().to_vec()),
        );
        assert_eq!(
            read_line(&mut input, 10).unwrap(),
            Line::Text("1234567\u{20ac}".into())
        );
    }

    #[test]
    fn a_line_over_the_limit_gives_its_first_bytes_to_look_at() {
        let mut data = b"{\"id\":7,\"q\":\"".to_vec();
        data.extend(vec![b'x'; 10_000]);
        data.extend_from_slice(b"\"}\n");
        let mut input = Cursor::new(data);
        let Line::TooLong { head } = read_line(&mut input, 100).unwrap() else {
            panic!("not too long");
        };
        assert!(head.starts_with("{\"id\":7,"), "{head:?}");
        assert_eq!(head.len(), HEAD);
    }
}
