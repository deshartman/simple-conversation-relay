//! Section 7.1 tests: the SSE parser.

use claude_messages_stream::{Error, RawFrame, SseParser};
use pretty_assertions::assert_eq;
use proptest::prelude::*;

fn parse_chunks(chunks: &[&[u8]]) -> Vec<RawFrame> {
    let mut p = SseParser::new();
    let mut out = Vec::new();
    for c in chunks {
        out.extend(p.push(c).unwrap());
    }
    out.extend(p.finish().unwrap());
    out
}

fn parse_all(bytes: &[u8]) -> Vec<RawFrame> {
    parse_chunks(&[bytes])
}

fn parse_cuts(bytes: &[u8], cuts: &[usize]) -> Vec<RawFrame> {
    let mut cuts: Vec<usize> = cuts.iter().map(|c| (*c).min(bytes.len())).collect();
    cuts.sort_unstable();
    let mut chunks: Vec<&[u8]> = Vec::new();
    let mut at = 0;
    for c in cuts {
        chunks.push(&bytes[at..c]);
        at = c;
    }
    chunks.push(&bytes[at..]);
    parse_chunks(&chunks)
}

fn simple(event: Option<&str>, data: &str) -> (Option<String>, String) {
    (event.map(str::to_owned), data.to_owned())
}

fn pairs(frames: &[RawFrame]) -> Vec<(Option<String>, String)> {
    frames
        .iter()
        .map(|f| (f.event.clone(), f.data.clone()))
        .collect()
}

/// Every single split, every pair of splits, and byte-by-byte give the same frames
/// (including the raw bytes) as one whole chunk.
fn assert_split_invariant(bytes: &[u8]) -> Vec<RawFrame> {
    let whole = parse_all(bytes);
    for i in 0..=bytes.len() {
        assert_eq!(parse_cuts(bytes, &[i]), whole, "single cut at {i}");
    }
    for i in 0..=bytes.len() {
        for j in i..=bytes.len() {
            assert_eq!(parse_cuts(bytes, &[i, j]), whole, "cuts at {i},{j}");
        }
    }
    let each: Vec<&[u8]> = bytes.chunks(1).collect();
    assert_eq!(parse_chunks(&each), whole, "byte by byte");
    whole
}

const ANTHROPIC: &[u8] = b"event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\"}}\n\n\
event: ping\n\
data: {\"type\": \"ping\"}\n\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"caf\xc3\xa9 \xe2\x82\xac \xf0\x9f\x98\x80\"}}\n\n";

#[test]
fn anthropic_stream_all_splits() {
    let frames = assert_split_invariant(ANTHROPIC);
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0].event.as_deref(), Some("message_start"));
    assert_eq!(frames[1].data, "{\"type\": \"ping\"}");
    assert!(frames[2].data.contains("caf\u{e9} \u{20ac} \u{1f600}"));
    let total: usize = frames.iter().map(|f| f.raw.len()).sum();
    assert_eq!(total, ANTHROPIC.len(), "raw frames cover the input exactly");
}

#[test]
fn raw_frame_is_exact_text() {
    let f = parse_all(b"event: a\r\ndata: x\r\n\r\n");
    assert_eq!(&f[0].raw[..], b"event: a\r\ndata: x\r\n\r\n");
}

#[test]
fn split_inside_multibyte_code_points() {
    // 3-byte euro and 4-byte emoji, split at every byte.
    let bytes = "data: \u{20ac}\u{1f600}\n\n".as_bytes();
    let f = assert_split_invariant(bytes);
    assert_eq!(f[0].data, "\u{20ac}\u{1f600}");
}

#[test]
fn split_between_cr_and_lf() {
    let f = parse_chunks(&[b"data: a\r", b"\ndata: b\r", b"\n\r", b"\n"]);
    assert_eq!(pairs(&f), vec![simple(None, "a\nb")]);
    assert_eq!(&f[0].raw[..], b"data: a\r\ndata: b\r\n\r\n");
}

#[test]
fn unicode_line_separators_stay_in_payload() {
    for sep in ["\u{2028}", "\u{2029}", "\u{85}"] {
        let text = format!("data: {{\"t\":\"a{sep}b\"}}\n\n");
        let f = assert_split_invariant(text.as_bytes());
        assert_eq!(f.len(), 1, "separator {sep:?}");
        assert_eq!(f[0].data, format!("{{\"t\":\"a{sep}b\"}}"));
    }
}

#[test]
fn mixed_line_endings() {
    let bytes = b"event: a\r\ndata: 1\r\n\r\nevent: b\ndata: 2\n\nevent: c\rdata: 3\r\r";
    let f = assert_split_invariant(bytes);
    assert_eq!(
        pairs(&f),
        vec![
            simple(Some("a"), "1"),
            simple(Some("b"), "2"),
            simple(Some("c"), "3")
        ]
    );
}

#[test]
fn lone_cr_is_a_terminator_and_blank_line() {
    let f = assert_split_invariant(b"data: x\r\rdata: y\r\r");
    assert_eq!(pairs(&f), vec![simple(None, "x"), simple(None, "y")]);
}

#[test]
fn lone_cr_at_end_of_input_terminates() {
    let f = assert_split_invariant(b"data: x\r");
    assert_eq!(pairs(&f), vec![simple(None, "x")]);
    let f = assert_split_invariant(b"data: x\r\r");
    assert_eq!(pairs(&f), vec![simple(None, "x")]);
}

#[test]
fn comments_are_ignored() {
    let f = assert_split_invariant(b": keep-alive\n\n: c1\ndata: x\n: c2\n\n");
    assert_eq!(pairs(&f), vec![simple(None, "x")]);
}

#[test]
fn multiple_data_lines_join_with_newline() {
    let f = assert_split_invariant(b"data: a\ndata: b\ndata:\ndata: c\n\n");
    assert_eq!(f[0].data, "a\nb\n\nc");
}

#[test]
fn no_space_after_colon_and_only_one_space_stripped() {
    let f = assert_split_invariant(b"data:a\n\ndata:  b\n\ndata\n\nevent:e\ndata: c\n\n");
    assert_eq!(
        pairs(&f),
        vec![
            simple(None, "a"),
            simple(None, " b"),
            simple(None, ""),
            simple(Some("e"), "c")
        ]
    );
}

#[test]
fn event_last_wins_and_id_retry_ignored() {
    let f = assert_split_invariant(b"event: a\nid: 7\nretry: 100\nevent: b\nfoo: bar\ndata: x\n\n");
    assert_eq!(pairs(&f), vec![simple(Some("b"), "x")]);
}

#[test]
fn frame_without_data_is_skipped_and_state_resets() {
    let f = assert_split_invariant(b"event: orphan\n\ndata: x\n\n");
    assert_eq!(pairs(&f), vec![simple(None, "x")]);
}

#[test]
fn bom_at_start_is_stripped_even_when_split() {
    let bytes = b"\xef\xbb\xbfdata: x\n\n";
    let f = assert_split_invariant(bytes);
    assert_eq!(pairs(&f), vec![simple(None, "x")]);
    assert_eq!(&f[0].raw[..], b"data: x\n\n");
}

#[test]
fn bom_only_at_stream_start() {
    let f = parse_all(b"data: a\n\n\xef\xbb\xbfdata: b\n\n");
    assert_eq!(
        pairs(&f),
        vec![simple(None, "a")],
        "a BOM later in the stream makes an unknown field name, so no data"
    );
}

#[test]
fn unterminated_trailing_frame_with_data_is_dispatched() {
    let f = assert_split_invariant(b"data: a\n\ndata: tail");
    assert_eq!(pairs(&f), vec![simple(None, "a"), simple(None, "tail")]);
    let f = assert_split_invariant(b"data: a\n\ndata: tail\n");
    assert_eq!(pairs(&f), vec![simple(None, "a"), simple(None, "tail")]);
}

#[test]
fn trailing_frame_without_data_is_not_dispatched() {
    let f = assert_split_invariant(b"data: a\n\nevent: x");
    assert_eq!(pairs(&f), vec![simple(None, "a")]);
}

#[test]
fn invalid_utf8_is_replaced_not_fatal() {
    let f = parse_all(b"data: a\xffb\n\n");
    assert_eq!(f[0].data, "a\u{fffd}b");
}

#[test]
fn oversized_line_is_rejected() {
    let mut p = SseParser::with_max_frame_size(64);
    let big = vec![b'a'; 100];
    let err = p.push(&big).unwrap_err();
    assert!(matches!(err, Error::FrameTooLarge));
    assert!(matches!(p.push(b"x"), Err(Error::FrameTooLarge)));
}

#[test]
fn oversized_frame_made_of_small_lines_is_rejected() {
    let mut p = SseParser::with_max_frame_size(64);
    let mut hit = false;
    for _ in 0..20 {
        if let Err(e) = p.push(b"data: 0123456789\n") {
            assert!(matches!(e, Error::FrameTooLarge));
            hit = true;
            break;
        }
    }
    assert!(hit);
}

#[test]
fn frame_within_limit_passes() {
    let mut p = SseParser::with_max_frame_size(64);
    let mut f = p.push(b"data: 0123456789\n\n").unwrap();
    f.extend(p.finish().unwrap());
    assert_eq!(f.len(), 1);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Random multi-way splits of a generated stream never change the frames.
    #[test]
    fn random_splits_equal_whole(
        parts in prop::collection::vec(
            prop_oneof![
                Just("event: x".to_owned()),
                Just("data: caf\u{e9} \u{20ac} \u{1f600}".to_owned()),
                Just("data: a\u{2028}b".to_owned()),
                Just("data:".to_owned()),
                Just(": comment".to_owned()),
                Just("id: 1".to_owned()),
                Just(String::new()),
                "[a-z :]{0,12}",
            ],
            0..16,
        ),
        eols in prop::collection::vec(prop_oneof![Just("\n"), Just("\r\n"), Just("\r")], 16),
        bom in any::<bool>(),
        cuts in prop::collection::vec(0usize..400, 0..8),
    ) {
        let mut bytes = Vec::new();
        if bom { bytes.extend_from_slice(b"\xef\xbb\xbf"); }
        for (i, part) in parts.iter().enumerate() {
            bytes.extend_from_slice(part.as_bytes());
            bytes.extend_from_slice(eols[i].as_bytes());
        }
        let whole = parse_all(&bytes);
        prop_assert_eq!(parse_cuts(&bytes, &cuts), whole);
    }

    /// Arbitrary bytes never panic and split-invariance still holds.
    #[test]
    fn arbitrary_bytes_split_invariant(
        bytes in prop::collection::vec(any::<u8>(), 0..200),
        cuts in prop::collection::vec(0usize..200, 0..6),
    ) {
        let whole = parse_all(&bytes);
        prop_assert_eq!(parse_cuts(&bytes, &cuts), whole);
    }
}
