//! Wire encoding and strict validation of optional launch tuning flags.

use super::{ControlError, Request, launch, launch_with_hotplug};

#[test]
fn tuning_flags_omit_suffix_when_default_and_round_trip_with_or_without_hotplug() {
    let plain = Request::Launch(launch()).encode();
    assert!(!plain.contains("tuning="));

    for (writeback, huge_pages, expected_bits) in
        [(true, false, "1"), (false, true, "2"), (true, true, "3")]
    {
        let tuned = Request::Launch(
            launch()
                .with_ephemeral_writeback(writeback)
                .with_huge_pages(huge_pages),
        );
        let encoded = tuned.encode();
        assert_eq!(encoded, format!("{plain} tuning={expected_bits}"));
        assert_eq!(Request::decode(&encoded), Ok(tuned));

        let with_hotplug = Request::Launch(
            launch_with_hotplug(1 << 30)
                .with_ephemeral_writeback(writeback)
                .with_huge_pages(huge_pages),
        );
        let encoded_hp = with_hotplug.encode();
        assert_eq!(
            encoded_hp,
            format!("{plain} {} tuning={expected_bits}", 1_u64 << 30)
        );
        assert_eq!(Request::decode(&encoded_hp), Ok(with_hotplug));
    }
}

#[test]
fn invalid_or_duplicate_tuning_tokens_fail_closed() {
    let plain = Request::Launch(launch()).encode();
    for bad in [
        format!("{plain} tuning="),
        format!("{plain} tuning=0"),
        format!("{plain} tuning=4"),
        format!("{plain} tuning=abc"),
        format!("{plain} tuning=1 tuning=2"),
        format!("{plain} {} tuning=0", 1_u64 << 30),
        format!("{plain} {} tuning=1 extra", 1_u64 << 30),
    ] {
        let err = Request::decode(&bad).expect_err(&bad);
        assert!(
            matches!(
                err,
                ControlError::InvalidValue("tuning") | ControlError::TrailingField
            ),
            "unexpected error for {bad}: {err:?}"
        );
    }
}
