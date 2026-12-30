use super::*;

#[test]
fn the_epoch_is_a_thursday() {
    let at = civil_from_epoch_ms(SignedUnixMillis::new(0), 0);
    assert_eq!((at.year, at.month, at.day), (1970, 1, 1));
    assert_eq!(WEEKDAY_NAMES[at.weekday], "Thu");
}

#[test]
fn a_negative_offset_can_walk_back_over_midnight() {
    // 1970-01-01 00:30:00 UTC in UTC-4 is 1969-12-31 20:30.
    let at = civil_from_epoch_ms(SignedUnixMillis::new(30 * 60 * 1000), -4 * 3600);
    assert_eq!((at.year, at.month, at.day), (1969, 12, 31));
    assert_eq!((at.hour, at.minute), (20, 30));
    assert_eq!(WEEKDAY_NAMES[at.weekday], "Wed");
}

#[test]
fn leap_day_is_a_day() {
    // 2024-02-29T12:00:00Z
    let at = civil_from_epoch_ms(SignedUnixMillis::new(1_709_208_000_000), 0);
    assert_eq!((at.year, at.month, at.day), (2024, 2, 29));
    assert_eq!(MONTH_NAMES[at.month as usize - 1], "Feb");
}

/// The epoch, the two directions an offset can go, and the year boundaries the era shift
/// exists to get right.
#[test]
fn wall_clock_reads_an_epoch_millisecond_as_a_date_and_a_time() {
    let cases = [
        // The epoch itself, and the offsets either side of it.
        (0_i64, 0_i32, "1970-01-01 00:00:00 +00:00"),
        (0, 3600, "1970-01-01 01:00:00 +01:00"),
        (0, -18_000, "1969-12-31 19:00:00 -05:00"),
        // An offset that carries the local time over a day boundary in each direction.
        (86_399_000, 3600, "1970-01-02 00:59:59 +01:00"),
        (3_600_000, -18_000, "1969-12-31 20:00:00 -05:00"),
        // An offset that is not a whole hour, which is what the minutes field is for.
        (0, 20_700, "1970-01-01 05:45:00 +05:45"),
        // A leap day, and the day after it.
        (1_709_208_000_000, 0, "2024-02-29 12:00:00 +00:00"),
        (1_709_294_400_000, 0, "2024-03-01 12:00:00 +00:00"),
        (
            1_709_208_000_000,
            -4 * 3600 - 1800,
            "2024-02-29 07:30:00 -04:30",
        ),
        // A non-leap century, which the /100 and /400 terms disagree about.
        (4_107_542_400_000, 0, "2100-03-01 00:00:00 +00:00"),
        // Well before the epoch, where truncating division would floor the wrong way.
        (-2_208_988_800_000, 0, "1900-01-01 00:00:00 +00:00"),
    ];
    for (epoch_ms, offset, expected) in cases {
        assert_eq!(
            wall_clock(SignedUnixMillis::new(epoch_ms), offset),
            expected,
            "{epoch_ms}ms at {offset}s"
        );
    }
}

/// The seconds of the day, at both ends of it: a rendering that read the hour off a
/// truncating division would put midnight and noon in the same place on a pre-epoch date.
#[test]
fn wall_clock_keeps_the_time_of_day_inside_the_day() {
    for day in [-800_i64, -1, 0, 1, 20_000] {
        let midnight = day * 86_400_000;
        assert!(
            wall_clock(SignedUnixMillis::new(midnight), 0).ends_with("00:00:00 +00:00"),
            "day {day} did not start at midnight: {}",
            wall_clock(SignedUnixMillis::new(midnight), 0)
        );
        assert!(
            wall_clock(SignedUnixMillis::new(midnight + 86_399_000), 0)
                .ends_with("23:59:59 +00:00"),
            "day {day} did not end a second before midnight: {}",
            wall_clock(SignedUnixMillis::new(midnight + 86_399_000), 0)
        );
    }
}
