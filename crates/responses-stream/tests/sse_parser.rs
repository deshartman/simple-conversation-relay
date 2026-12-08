use responses_stream::sse::{RawFrame, SseDecoder, SseError};

type Out = Vec<Result<RawFrame, SseError>>;

fn decode_chunks(chunks: &[&[u8]]) -> Out {
    let mut d = SseDecoder::new();
    let mut out = Vec::new();
    for c in chunks {
        d.push(c, &mut out);
    }
    d.finish(&mut out);
    out
}

fn decode(bytes: &[u8]) -> Out {
    decode_chunks(&[bytes])
}

fn ok(out: Out) -> Vec<RawFrame> {
    out.into_iter().map(|r| r.expect("frame ok")).collect()
}

fn datas(out: Out) -> Vec<String> {
    ok(out).into_iter().map(|f| f.data).collect()
}

const FIXTURES: &[(&str, &[u8], usize)] = &[
    (
        "openai_text",
        include_bytes!("fixtures/openai_text.sse"),
        12,
    ),
    (
        "openai_toolcall",
        include_bytes!("fixtures/openai_toolcall.sse"),
        11,
    ),
    (
        "litellm_missing_fields",
        include_bytes!("fixtures/litellm_missing_fields.sse"),
        10,
    ),
    (
        "unknown_events",
        include_bytes!("fixtures/unknown_events.sse"),
        5,
    ),
    ("failed", include_bytes!("fixtures/failed.sse"), 3),
    ("crlf", include_bytes!("fixtures/crlf.sse"), 4),
    ("u2028", include_bytes!("fixtures/u2028.sse"), 3),
];

#[test]
fn fixtures_parse_to_expected_frame_counts() {
    for (name, bytes, n) in FIXTURES {
        assert_eq!(ok(decode(bytes)).len(), *n, "{name}");
    }
}

#[test]
fn fixtures_split_at_every_offset_two_way() {
    for (name, bytes, _) in FIXTURES {
        let reference = decode(bytes);
        for i in 0..=bytes.len() {
            let got = decode_chunks(&[&bytes[..i], &bytes[i..]]);
            assert_eq!(got, reference, "{name} split at {i}");
        }
    }
}

#[test]
fn fixtures_one_byte_at_a_time() {
    for (name, bytes, _) in FIXTURES {
        let reference = decode(bytes);
        let chunks: Vec<&[u8]> = bytes.chunks(1).collect();
        assert_eq!(decode_chunks(&chunks), reference, "{name}");
    }
}

#[test]
fn small_fixtures_split_at_every_pair_of_offsets() {
    for (name, bytes, _) in FIXTURES {
        if !matches!(*name, "crlf" | "u2028" | "failed") {
            continue;
        }
        let reference = decode(bytes);
        for i in 0..=bytes.len() {
            for j in i..=bytes.len() {
                let got = decode_chunks(&[&bytes[..i], &bytes[i..j], &bytes[j..]]);
                assert_eq!(got, reference, "{name} split at {i},{j}");
            }
        }
    }
}

#[test]
fn pseudo_random_multi_splits() {
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for (name, bytes, _) in FIXTURES {
        let reference = decode(bytes);
        for _ in 0..200 {
            let mut cuts: Vec<usize> = (0..6)
                .map(|_| (next() as usize) % (bytes.len() + 1))
                .collect();
            cuts.sort_unstable();
            let mut chunks = Vec::new();
            let mut prev = 0;
            for c in cuts {
                chunks.push(&bytes[prev..c]);
                prev = c;
            }
            chunks.push(&bytes[prev..]);
            assert_eq!(decode_chunks(&chunks), reference, "{name}");
        }
    }
}

#[test]
fn u2028_u2029_u0085_do_not_split_lines() {
    let frames = ok(decode(include_bytes!("fixtures/u2028.sse")));
    assert_eq!(frames.len(), 3);
    let raw: serde_free::Delta = serde_free::delta(&frames[0].data);
    assert_eq!(raw, "a\u{2028}b\u{2029}c\u{85}d");
    let escaped = serde_free::delta(&frames[1].data);
    assert_eq!(escaped, "a\\u2028b\\u2029c\\u0085d");
    assert_eq!(
        frames[0].event.as_deref(),
        Some("response.output_text.delta")
    );
}

/// Minimal extraction so the parser tests need no dependencies.
mod serde_free {
    pub type Delta = String;
    pub fn delta(data: &str) -> String {
        let key = "\"delta\":\"";
        let start = data.find(key).unwrap() + key.len();
        let end = data[start..].find('"').unwrap() + start;
        data[start..end].to_string()
    }
}

#[test]
fn lf_crlf_and_lone_cr() {
    for sep in ["\n", "\r\n", "\r"] {
        let input = format!("data: a{sep}{sep}data: b{sep}{sep}");
        assert_eq!(datas(decode(input.as_bytes())), ["a", "b"], "sep {sep:?}");
    }
}

#[test]
fn mixed_terminators() {
    let input = b"data: a\r\n\r\ndata: b\r\rdata: c\n\ndata: d\n\r\n";
    assert_eq!(datas(decode(input)), ["a", "b", "c", "d"]);
}

#[test]
fn cr_then_lf_split_across_chunks_is_one_terminator() {
    let got = decode_chunks(&[b"data: a\r", b"\n\r", b"\ndata: b\r\n\r\n"]);
    assert_eq!(datas(got), ["a", "b"]);
}

#[test]
fn split_inside_multibyte_codepoints() {
    let s = "data: caf\u{e9} \u{1F600} \u{2028} end\n\n";
    let bytes = s.as_bytes();
    for i in 0..=bytes.len() {
        let got = decode_chunks(&[&bytes[..i], &bytes[i..]]);
        assert_eq!(
            datas(got),
            ["caf\u{e9} \u{1F600} \u{2028} end"],
            "split {i}"
        );
    }
}

#[test]
fn comments_and_keepalives_are_ignored() {
    let got = decode(b": ping\n\n: another\ndata: x\n: mid\n\n");
    assert_eq!(datas(got), ["x"]);
}

#[test]
fn multi_line_data_is_joined_with_lf() {
    assert_eq!(datas(decode(b"data: a\ndata: b\ndata:c\n\n")), ["a\nb\nc"]);
}

#[test]
fn data_without_space_and_with_extra_space() {
    assert_eq!(datas(decode(b"data:x\n\ndata:  y\n\n")), ["x", " y"]);
}

#[test]
fn field_without_colon_is_empty_value() {
    let got = ok(decode(b"data\n\n"));
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].data, "");
}

#[test]
fn empty_data_line_dispatches_empty_frame() {
    assert_eq!(datas(decode(b"data:\n\n")), [""]);
}

#[test]
fn event_only_frame_is_dropped() {
    assert!(decode(b"event: foo\n\n").is_empty());
    let got = ok(decode(b"event: foo\n\ndata: x\n\n"));
    assert_eq!(got.len(), 1);
    assert_eq!(
        got[0].event, None,
        "event name does not leak into next frame"
    );
}

#[test]
fn event_id_retry_fields() {
    let got = ok(decode(
        b"event: e\nid: 7\nretry: 1500\ndata: x\n\nretry: nope\ndata: y\n\n",
    ));
    assert_eq!(got[0].event.as_deref(), Some("e"));
    assert_eq!(got[0].id.as_deref(), Some("7"));
    assert_eq!(got[0].retry, Some(1500));
    assert_eq!(got[1].retry, None);
}

#[test]
fn bom_is_stripped_once_even_when_split() {
    assert_eq!(datas(decode(b"\xEF\xBB\xBFdata: a\n\n")), ["a"]);
    let got = decode_chunks(&[b"\xEF", b"\xBB", b"\xBFdata: a\n\ndata: b\n\n"]);
    assert_eq!(datas(got), ["a", "b"]);
    // A second BOM later in the stream is not stripped (it ends up in the field name).
    assert_eq!(datas(decode(b"data: a\n\n\xEF\xBB\xBFdata: b\n\n")), ["a"]);
}

#[test]
fn final_frame_without_blank_line_is_dispatched_at_eof() {
    assert_eq!(datas(decode(b"data: a\n\ndata: b\n")), ["a", "b"]);
    assert_eq!(datas(decode(b"data: a\n\ndata: b")), ["a", "b"]);
    assert_eq!(datas(decode(b"data: a\r")), ["a"]);
}

#[test]
fn oversize_frame_errors_then_decoder_recovers() {
    let mut d = SseDecoder::with_max_frame_size(32);
    let mut out = Vec::new();
    d.push(b"data: ok\n\n", &mut out);
    d.push(b"data: ", &mut out);
    d.push(&[b'x'; 100], &mut out);
    d.push(b"\ndata: more\n\ndata: fine\n\n", &mut out);
    d.finish(&mut out);
    assert_eq!(out.len(), 3, "{out:?}");
    assert_eq!(out[0].as_ref().unwrap().data, "ok");
    assert_eq!(out[1], Err(SseError::FrameTooLarge));
    assert_eq!(out[2].as_ref().unwrap().data, "fine");
}

#[test]
fn oversize_across_many_data_lines() {
    let mut d = SseDecoder::with_max_frame_size(20);
    let mut out = Vec::new();
    d.push(b"data: 0123456789\ndata: 0123456789\n\n", &mut out);
    d.finish(&mut out);
    assert_eq!(out, vec![Err(SseError::FrameTooLarge)]);
}

#[test]
fn invalid_utf8_is_an_error_and_decoder_continues() {
    let got = decode(b"data: \xff\xfe bad\n\ndata: good\n\n");
    assert_eq!(got.len(), 2);
    match &got[0] {
        Err(SseError::InvalidUtf8 { lossy }) => assert!(lossy.contains("bad")),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(got[1].as_ref().unwrap().data, "good");
}

#[test]
fn nul_in_id_is_ignored() {
    let got = ok(decode(b"id: a\0b\ndata: x\n\n"));
    assert_eq!(got[0].id, None);
}
