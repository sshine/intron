use intron_core::session_index::SessionIndex;
use std::path::PathBuf;

#[test]
fn a_child_session_carries_its_parent_link_in_the_index() {
    let mut index = SessionIndex::default();
    let info = index.create_child(
        "proj",
        PathBuf::from("/tmp"),
        "parent-1",
        "general",
        "review parser",
        "review parser",
    );
    assert_eq!(info.parent_id.as_deref(), Some("parent-1"));
    assert_eq!(info.agent.as_deref(), Some("general"));
    assert_eq!(info.description.as_deref(), Some("review parser"));

    let json = serde_json::to_value(&info).expect("serialize");
    assert_eq!(json["parentId"], "parent-1");
    assert_eq!(json["agent"], "general");
    assert_eq!(json["description"], "review parser");

    let parent = index.create("proj", PathBuf::from("/tmp"));
    let json = serde_json::to_value(&parent).expect("serialize");
    assert!(json.get("parentId").is_none());
    assert!(json.get("agent").is_none());
    assert!(json.get("description").is_none());
}

#[test]
fn an_old_index_without_child_fields_loads_unchanged() {
    let json = r#"{"sessions":[{"id":"s1","projectId":"p","createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:00:00.000Z","title":"old","startDirectory":"/tmp"}]}"#;
    let index: SessionIndex = serde_json::from_str(json).expect("old index");
    assert_eq!(index.sessions.len(), 1);
    assert!(index.sessions[0].parent_id.is_none());
    assert!(index.sessions[0].agent.is_none());
    assert!(index.sessions[0].description.is_none());
}
