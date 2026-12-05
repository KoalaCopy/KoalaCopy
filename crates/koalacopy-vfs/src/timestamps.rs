//! Lossless Unix timestamp conversion, including valid dates before 1970.
use std::io;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const NANOS_PER_SECOND: i128 = 1_000_000_000;

/// Canonical Unix representation: seconds are floored, nanos are nonnegative.
/// For example, 0.25 seconds before the epoch is (-1, 750_000_000).
pub fn system_time_to_unix_parts(time: SystemTime) -> io::Result<(i64, u32)> {
    let signed_nanos = match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => i128::try_from(duration.as_nanos()),
        Err(before) => i128::try_from(before.duration().as_nanos()).map(|nanos| -nanos),
    }
    .map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "file timestamp exceeds signed nanosecond range",
        )
    })?;
    let seconds = i64::try_from(signed_nanos.div_euclid(NANOS_PER_SECOND)).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "file timestamp exceeds signed Unix second range",
        )
    })?;
    Ok((seconds, signed_nanos.rem_euclid(NANOS_PER_SECOND) as u32))
}

pub fn system_time_from_unix_parts(seconds: i64, nanos: u32) -> io::Result<SystemTime> {
    if nanos >= NANOS_PER_SECOND as u32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file timestamp nanoseconds must be less than one second",
        ));
    }
    let signed = i128::from(seconds) * NANOS_PER_SECOND + i128::from(nanos);
    let magnitude = signed.unsigned_abs();
    let duration = Duration::new(
        u64::try_from(magnitude / NANOS_PER_SECOND as u128).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "file timestamp duration exceeds platform range",
            )
        })?,
        (magnitude % NANOS_PER_SECOND as u128) as u32,
    );
    if signed < 0 {
        UNIX_EPOCH.checked_sub(duration)
    } else {
        UNIX_EPOCH.checked_add(duration)
    }
    .ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "file timestamp is outside platform SystemTime range",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_epoch_time_roundtrips_without_clamping_or_losing_subseconds() {
        for (seconds, nanos) in [
            (-11_644_473_600, 0),
            (-11_644_473_600, 100),
            (-1, 999_999_900),
            (-1, 0),
            (0, 0),
            (0, 100),
            (1_700_000_000, 123_456_700),
        ] {
            let time = system_time_from_unix_parts(seconds, nanos).unwrap();
            assert_eq!(system_time_to_unix_parts(time).unwrap(), (seconds, nanos));
        }
        assert_eq!(
            system_time_to_unix_parts(UNIX_EPOCH - Duration::from_millis(250)).unwrap(),
            (-1, 750_000_000)
        );
        assert!(system_time_from_unix_parts(0, 1_000_000_000).is_err());
    }
}
