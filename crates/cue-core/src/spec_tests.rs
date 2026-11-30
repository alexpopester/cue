use super::*;

#[test]
fn frames_roundtrip_and_track_logical_offsets() {
    let mut buf = Vec::new();
    write_frame(&mut buf, Stream::Stdout, 10, b"hello ").unwrap();
    write_frame(&mut buf, Stream::Stderr, 11, b"oops\n").unwrap();
    write_frame(&mut buf, Stream::System, 12, b"[done]").unwrap();

    let mut r = FrameReader::new();
    let frames = r.feed(&buf);
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0].stream, Stream::Stdout);
    assert_eq!(frames[0].data, b"hello ");
    assert_eq!(frames[0].offset, 0);
    assert_eq!(frames[1].offset, 6);
    assert_eq!(frames[2].offset, 11);
    assert_eq!(r.logical_offset(), 17);
}

#[test]
fn reader_handles_partial_frames_across_reads() {
    let mut buf = Vec::new();
    write_frame(&mut buf, Stream::Stdout, 1, b"abcdef").unwrap();
    write_frame(&mut buf, Stream::Stdout, 2, b"ghij").unwrap();
    let mut r = FrameReader::new();
    let mut got = Vec::new();
    for chunk in buf.chunks(3) {
        got.extend(r.feed(chunk));
    }
    assert_eq!(got.len(), 2);
    assert_eq!(got[1].data, b"ghij");
    assert_eq!(got[1].offset, 6);
}

#[test]
fn skip_until_offset_trims_the_first_frame() {
    let mut buf = Vec::new();
    write_frame(&mut buf, Stream::Stdout, 1, b"abcdef").unwrap();
    write_frame(&mut buf, Stream::Stdout, 2, b"ghij").unwrap();
    let mut r = FrameReader::new();
    let frames: Vec<_> = r
        .feed(&buf)
        .into_iter()
        .filter_map(|f| f.from_offset(4))
        .collect();
    assert_eq!(frames[0].data, b"ef");
    assert_eq!(frames[0].offset, 4);
    assert_eq!(frames[1].data, b"ghij");
}

#[test]
fn exit_info_json_shape() {
    let e = ExitInfo {
        state: RunState::Failed,
        exit_code: Some(3),
        signal: None,
        started_at: 1,
        ended_at: 2,
        truncated: false,
        error: None,
    };
    let j = serde_json::to_value(&e).unwrap();
    assert_eq!(j["state"], "failed");
    assert_eq!(j["exit_code"], 3);
}

#[test]
fn socket_path_uses_run_dir_when_short_and_a_short_fallback_otherwise() {
    let short = std::path::Path::new("/var/lib/cue/runs/01ABC");
    assert_eq!(socket_path(short), short.join(SOCK));
    let long = std::path::PathBuf::from(format!("/{}/01ABC", "x".repeat(120)));
    let p = socket_path(&long);
    assert!(p.as_os_str().len() <= 100, "{}", p.display());
    assert_eq!(p, socket_path(&long), "deterministic");
    assert_ne!(
        p,
        socket_path(&long.with_file_name("01ABD")),
        "unique per run dir"
    );
}
