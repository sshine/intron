use uuid::Uuid;

/// The tag in front of a session id, so it is recognizable wherever it is
/// printed: a log line, a socket name, a session list or `--session`.
pub const SESSION_PREFIX: &str = "intr_";

/// Base-36 digits: a lowercase alphanumeric id is also a filename, and a
/// lexicographic sort is a creation sort.
const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// Nine base-36 digits of milliseconds cover roughly 3200 years, so the
/// timestamp field keeps its width and the sort stays chronological.
const TIME_DIGITS: usize = 9;

/// Eight base-36 digits of v4 randomness. The timestamp separates ids made in
/// different milliseconds; this separates the ones made together.
const RANDOM_DIGITS: usize = 8;

fn base36(mut value: u128, min_width: usize) -> String {
    let mut digits: Vec<u8> = Vec::with_capacity(min_width);
    loop {
        digits.push(DIGITS[(value % 36) as usize]);
        value /= 36;
        if value == 0 && digits.len() >= min_width {
            break;
        }
    }
    digits.reverse();
    String::from_utf8(digits).expect("base-36 digits are ASCII")
}

fn random_base36(width: usize) -> String {
    base36(Uuid::new_v4().as_u128() % 36u128.pow(width as u32), width)
}

/// Time-prefixed ids so `ls` and session lists sort by creation without a
/// database. Seventeen characters: nine of millis, eight of randomness.
pub fn new_id() -> String {
    let millis = chrono::Utc::now().timestamp_millis().max(0) as u128;
    format!(
        "{}{}",
        base36(millis, TIME_DIGITS),
        random_base36(RANDOM_DIGITS)
    )
}

/// A session id is a prefixed [`new_id`]. The prefix is not part of the file
/// name's sort key, so a directory of session files still lists in creation
/// order.
pub fn new_session_id() -> String {
    format!("{SESSION_PREFIX}{}", new_id())
}

pub fn shorten(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let shortened: String = text.chars().take(limit).collect();
    format!("{shortened}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base36_pads_to_a_fixed_width_and_grows_past_it() {
        assert_eq!(base36(0, 9), "000000000");
        assert_eq!(base36(35, 2), "0z");
        assert_eq!(base36(36, 2), "10");
        assert_eq!(base36(36u128.pow(9), 9).len(), 10);
    }

    #[test]
    fn later_millis_sort_lexicographically() {
        let early = base36(1_700_000_000_000, TIME_DIGITS);
        let late = base36(1_800_000_000_000, TIME_DIGITS);
        assert_eq!(early.len(), late.len());
        assert!(early < late);
    }

    #[test]
    fn ids_are_compact_and_prefixed() {
        let id = new_id();
        assert_eq!(id.len(), TIME_DIGITS + RANDOM_DIGITS);
        assert!(
            id.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        );

        let session = new_session_id();
        assert_eq!(
            session.len(),
            SESSION_PREFIX.len() + TIME_DIGITS + RANDOM_DIGITS
        );
        assert!(session.starts_with("intr_"));
    }
}
