use commonware_codec::Encode as _;

use super::*;

fn frames() -> [Frame; 4] {
    [
        Frame::Stated {
            channel: 7,
            token: 300,
            message: IoBuf::from(b"ask"),
        },
        Frame::Credit {
            channel: 7,
            amount: 128,
        },
        Frame::Refused {
            channel: 7,
            token: 300,
        },
        Frame::CreditBefore {
            channel: 7,
            amount: 128,
        },
    ]
}

fn read(mut encoded: IoBuf, max: usize) -> Result<Frame, Error> {
    let kind = u8::read(&mut encoded)?;
    Frame::read(kind, &mut encoded, max)
}

#[test]
fn each_frame_reads_back_as_it_was_written_under_its_own_number() {
    let kinds = [STATED, CREDIT, REFUSED, CREDIT_BEFORE];
    for (frame, kind) in frames().into_iter().zip(kinds) {
        let encoded = IoBuf::from(frame.encode());
        assert_eq!(encoded.len(), frame.encode_size());
        assert_eq!(encoded.as_ref()[0], kind);
        assert_eq!(read(encoded, 3).unwrap(), frame);
    }
    assert_eq!(kinds, [208, 209, 210, 3]);
}

#[test]
fn a_number_upstream_may_take_is_no_frame_of_ours() {
    for free in (0..=255).filter(|kind| ![3, 208, 209, 210].contains(kind)) {
        let read = Frame::read(free, &mut IoBuf::from(vec![0, 0]), 0);
        assert!(matches!(read, Err(Error::InvalidEnum(kind)) if kind == free));
    }
}

#[test]
fn a_message_framed_in_place_is_the_frame_written_whole() {
    let [stated, ..] = frames();
    let framed = Frame::stated(7, 300, IoBufs::from(IoBuf::from(b"ask")));
    assert_eq!(framed.coalesce(), IoBuf::from(stated.encode()));
}

#[test]
fn a_stated_message_past_the_limit_does_not_read() {
    let [stated, ..] = frames();
    let encoded = IoBuf::from(stated.encode());
    assert!(matches!(read(encoded, 2), Err(Error::InvalidLength(3))));
}

#[test]
fn a_stated_message_adds_no_more_than_its_token_to_a_data_frame() {
    let longest = Frame::Stated {
        channel: u64::MAX,
        token: u64::MAX,
        message: IoBuf::from(b""),
    };
    let data_frame = 1 + UInt(u64::MAX).encode_size() + 1;
    let added = longest.encode_size() - data_frame;
    assert_eq!(added, TOKEN_OVERHEAD as usize);
}
