use chrono::{DateTime, TimeZone, Utc};
use ocean_agent_sdk::extension_lifecycle::MillisecondTimestamp;

fn at(nanos: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 14, 15, 9, 26)
        .unwrap()
        .with_nanosecond_for_test(nanos)
}

trait WithNanos {
    fn with_nanosecond_for_test(self, nanos: u32) -> Self;
}

impl WithNanos for DateTime<Utc> {
    fn with_nanosecond_for_test(self, nanos: u32) -> Self {
        chrono::Timelike::with_nanosecond(&self, nanos).unwrap()
    }
}

#[test]
fn truncates_sub_millisecond_nanoseconds() {
    let value = MillisecondTimestamp::new(at(123_456_789)).value();
    assert_eq!(chrono::Timelike::nanosecond(&value), 123_000_000);
}

#[test]
fn truncates_rather_than_rounds() {
    let value = MillisecondTimestamp::new(at(999_999_999)).value();
    assert_eq!(chrono::Timelike::nanosecond(&value), 999_000_000);
}

#[test]
fn whole_millisecond_time_is_unchanged() {
    let input = at(456_000_000);
    assert_eq!(MillisecondTimestamp::new(input).value(), input);

    let whole_second = at(0);
    assert_eq!(
        MillisecondTimestamp::new(whole_second).value(),
        whole_second
    );
}

#[test]
fn sub_millisecond_only_input_truncates_to_the_whole_second() {
    let value = MillisecondTimestamp::new(at(999_999)).value();
    assert_eq!(value, at(0));
}

#[test]
fn seconds_and_date_are_preserved() {
    let input = at(123_456_789);
    let value = MillisecondTimestamp::new(input).value();
    assert_eq!(value.timestamp(), input.timestamp());
    assert_eq!(value.date_naive(), input.date_naive());
    assert_eq!(
        value.format("%Y-%m-%dT%H:%M:%S").to_string(),
        "2026-03-14T15:09:26"
    );
}

#[test]
fn new_is_idempotent() {
    let once = MillisecondTimestamp::new(at(123_456_789));
    assert_eq!(MillisecondTimestamp::new(once.value()), once);
}

#[test]
fn serde_round_trip_preserves_value() {
    let original = MillisecondTimestamp::new(at(123_456_789));
    let json = serde_json::to_string(&original).unwrap();
    assert_eq!(json, "\"2026-03-14T15:09:26.123Z\"");

    let decoded: MillisecondTimestamp = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.value(), original.value());
    assert_eq!(decoded, original);
}

#[test]
fn deserialize_rejects_non_canonical_precision() {
    let result = serde_json::from_str::<MillisecondTimestamp>("\"2026-03-14T15:09:26.123456Z\"");
    assert!(result.is_err());
}
