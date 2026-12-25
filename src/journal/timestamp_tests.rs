use super::{parse_artifact_timestamp, parse_since, TimestampStatus};

/// The canonical and legacy forms of one instant filter identically:
/// a stamp without the `Z` names the same UTC time as the same digits
/// with it, so no reading of a filename can depend on which form a
/// writer produced.
#[test]
fn legacy_and_canonical_forms_of_one_instant_agree() {
    let canonical = parse_artifact_timestamp("20260701T120000Z").unwrap();
    let legacy = parse_artifact_timestamp("20260701T120000").unwrap();
    assert_eq!(canonical, legacy);
    assert_eq!(
        TimestampStatus::classify("20260701T120000Z"),
        TimestampStatus::Canonical
    );
    assert_eq!(
        TimestampStatus::classify("20260701T120000"),
        TimestampStatus::Legacy
    );
}

/// A stamp in neither form is invalid, not zero, not "now", not a date
/// guessed from the digits that do parse.
#[test]
fn a_neither_form_stamp_is_invalid() {
    assert_eq!(parse_artifact_timestamp("not-a-stamp"), None);
    assert_eq!(parse_artifact_timestamp("20260701T120000+05:00"), None);
    assert_eq!(
        TimestampStatus::classify("not-a-stamp"),
        TimestampStatus::Invalid
    );
}

/// The archive-age rule (accepts both forms) and the open-age rule must
/// agree on legacy dates, which they do by sharing this one parser; the
/// probe asserts the shared input convention itself.
#[test]
fn parse_since_takes_both_stamp_forms_and_rfc3339() {
    let from_stamp = parse_since("20260701T120000Z").unwrap();
    let from_legacy = parse_since("20260701T120000").unwrap();
    let from_rfc = parse_since("2026-07-01T12:00:00Z").unwrap();
    assert_eq!(from_stamp, from_rfc);
    assert_eq!(from_legacy, from_rfc);
}
