use uuid::Uuid;

/// Time-prefixed ids so `ls` and session lists sort by creation without a
/// database.
pub fn new_id() -> String {
    let millis = chrono::Utc::now().timestamp_millis().max(0) as u128;
    let uuid = Uuid::new_v4().simple().to_string();
    format!("{millis:013x}{}", &uuid[..16])
}

pub fn shorten(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let shortened: String = text.chars().take(limit).collect();
    format!("{shortened}…")
}
