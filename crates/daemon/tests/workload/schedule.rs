//! 4 小时压测的分段频率调度。

const MINUTE_SECONDS: u64 = 60;
const BOOST_START_SECONDS: u64 = 120 * MINUTE_SECONDS;
const BURST_START_SECONDS: u64 = BOOST_START_SECONDS + 90 * MINUTE_SECONDS;
const BURST_END_SECONDS: u64 = BURST_START_SECONDS + 20 * MINUTE_SECONDS;
const BURST_SECONDS_PER_MINUTE: u64 = 10;

pub fn hz(elapsed_seconds: u64) -> u32 {
    if elapsed_seconds < BOOST_START_SECONDS {
        100
    } else if elapsed_seconds < BURST_START_SECONDS {
        130
    } else if elapsed_seconds < BURST_END_SECONDS {
        let second_in_minute = (elapsed_seconds - BURST_START_SECONDS) % MINUTE_SECONDS;
        if second_in_minute < BURST_SECONDS_PER_MINUTE {
            200
        } else {
            100
        }
    } else {
        100
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: u64 = 60;

    #[test]
    fn base_segment_is_100_hz() {
        assert_eq!(hz(0), 100);
        assert_eq!(hz(120 * MINUTE - 1), 100);
    }

    #[test]
    fn boost_segment_switches_at_120_minutes() {
        assert_eq!(hz(120 * MINUTE), 130);
        assert_eq!(hz(210 * MINUTE - 1), 130);
    }

    #[test]
    fn burst_segment_uses_200_hz_for_first_10_seconds_of_each_minute() {
        for minute in 210..230 {
            let start = minute * MINUTE;
            assert_eq!(hz(start), 200);
            assert_eq!(hz(start + 9), 200);
            assert_eq!(hz(start + 10), 100);
            assert_eq!(hz(start + MINUTE - 1), 100);
        }
        assert_eq!(hz(230 * MINUTE - 1), 100);
    }

    #[test]
    fn recovery_segment_and_after_are_100_hz() {
        assert_eq!(hz(230 * MINUTE), 100);
        assert_eq!(hz(240 * MINUTE - 1), 100);
        assert_eq!(hz(240 * MINUTE), 100);
    }
}
