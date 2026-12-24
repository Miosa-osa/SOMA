//! How a stream's frames are followed, whatever pieces they arrive in.

use bytes::Bytes;

use super::{FrameBoundaries, MAX_FRAME_BYTES, Refused};

/// The pieces a request stream passes on, and whether it may end after them.
fn followed(chunks: &[&[u8]]) -> Result<(Vec<Bytes>, bool), Refused> {
    let mut frames = FrameBoundaries::request();
    let mut passed = Vec::new();
    for chunk in chunks {
        let mut chunk = Bytes::copy_from_slice(chunk);
        while !chunk.is_empty() {
            passed.extend(frames.next(&mut chunk)?);
        }
    }
    Ok((passed, frames.may_end()))
}

#[test]
fn a_frame_that_means_nothing_is_taken_out_and_every_other_comes_whole_however_it_is_split() {
    // HEADERS(2), DATA(0), DATA(0) with a two-byte length, DATA(3), an unknown frame, and one of
    // HTTP/2, which `h3` refuses.
    let stream: &[u8] = &[
        1, 2, 9, 9, 0, 0, 0, 0x40, 0, 0, 3, b'a', b'b', b'c', 0x21, 1, 7, 6, 1, 7,
    ];
    let bytewise: Vec<&[u8]> = stream.chunks(1).collect();
    for (chunks, data) in [
        (&[stream][..], &[&b"abc"[..]][..]),
        (&bytewise, &[b"a", b"b", b"c"]),
    ] {
        let (passed, may_end) = followed(chunks).expect("framed");
        let kept = [&[&[1, 2, 9, 9][..], &[0, 3]], data, &[&[6, 1, 7]]].concat();
        assert_eq!(passed, kept);
        assert!(may_end);
    }
}

/// Nothing in `h3` waits between them, so a request that is made of them is refused. A body that
/// has some between its bytes is not, and neither is a control stream, which is followed in turns.
#[test]
fn only_so_many_frames_that_mean_nothing_may_follow_each_other_in_a_request() {
    for frame in [[0x21, 0], [0, 0]] {
        assert_eq!(followed(&[&frame.repeat(65)]), Err(Refused::TooMany));
        let body = [frame.repeat(64), vec![0, 1, b'a']].concat().repeat(3);
        assert_eq!(followed(&[&body]).expect("a body").0.len(), 6);
    }

    let mut control = FrameBoundaries::unidirectional();
    let mut chunk = Bytes::from([vec![0], [0x21, 0].repeat(1_000)].concat());
    assert_eq!(control.next(&mut chunk), Ok(Some(Bytes::from_static(&[0]))));
    let mut turns = 0;
    while !chunk.is_empty() {
        assert_eq!(control.next(&mut chunk), Ok(None));
        turns += 1;
    }
    assert!(turns > 10, "{turns}");
}

#[test]
fn a_stream_inside_a_frame_may_not_end() {
    for (stream, may_end) in [
        (&[0, 5, b'a', b'b'][..], false),
        (&[1, 5, b'a', b'b'], false),
        (&[0], false),
        (&[0, 0x40], false),
        (&[0, 2, b'a', b'b'], true),
    ] {
        assert_eq!(followed(&[stream]).expect("framed").1, may_end);
    }
}

/// `h3` 0.0.8 waits for more of an identifier frame that is over, and reads what follows an
/// identifier inside one as further frames, so neither may reach it.
#[test]
fn a_frame_h3_would_wait_past_the_end_of_is_refused() {
    for kind in [3, 7, 13] {
        assert_eq!(followed(&[&[kind, 0]]), Err(Refused::Unframed), "{kind}");
        assert_eq!(
            followed(&[&[kind, 1, 0x40]]),
            Err(Refused::Unframed),
            "{kind}"
        );
        assert_eq!(
            followed(&[&[kind, 3, 0, 1, 9]]),
            Err(Refused::Unframed),
            "{kind}"
        );
        assert!(followed(&[&[kind, 1, 0]]).is_ok(), "{kind}");
    }
    assert_eq!(followed(&[&[5, 0]]), Err(Refused::Unframed));
}

#[test]
fn a_frame_other_than_data_is_refused_at_its_header_past_the_limit() {
    let header = |kind: u8, length: u64| {
        let mut header = vec![kind];
        header.extend((length | 0x8000_0000).to_be_bytes()[4..].iter());
        header
    };
    for kind in [1, 4, 5, 0x21] {
        assert!(followed(&[&header(kind, MAX_FRAME_BYTES)]).is_ok());
        assert_eq!(
            followed(&[&header(kind, MAX_FRAME_BYTES + 1)]),
            Err(Refused::TooLong)
        );
    }
    assert!(followed(&[&header(0, 1 << 29)]).is_ok(), "DATA is streamed");
}
