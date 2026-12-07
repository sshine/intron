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

#[test]
fn a_child_index_entry_can_record_its_model_and_effort() {
    let mut index = SessionIndex::default();
    let child = index.create_child(
        "proj",
        PathBuf::from("/tmp"),
        "parent-1",
        "general",
        "review parser",
        "review parser",
    );
    assert_eq!(child.model, None);
    index.set_child_model(&child.id, "mock/scripted", Some("high"));
    let stored = index.get(&child.id).expect("child");
    assert_eq!(stored.model.as_deref(), Some("mock/scripted"));
    assert_eq!(stored.effort.as_deref(), Some("high"));

    let json = serde_json::to_value(stored).expect("serialize");
    assert_eq!(json["model"], "mock/scripted");
    assert_eq!(json["effort"], "high");

    let text = serde_json::to_string(&index).expect("index json");
    let loaded: SessionIndex = serde_json::from_str(&text).expect("reload");
    let stored = loaded.get(&child.id).expect("reloaded child");
    assert_eq!(stored.model.as_deref(), Some("mock/scripted"));
    assert_eq!(stored.effort.as_deref(), Some("high"));
}

#[test]
fn children_are_direct_oldest_first_and_descendants_carry_depth() {
    let mut index = SessionIndex::default();
    let root = index.create("proj", PathBuf::from("/tmp"));
    let first = index.create_child(
        "proj",
        PathBuf::from("/tmp"),
        root.id.clone(),
        "general",
        "first",
        "first",
    );
    let second = index.create_child(
        "proj",
        PathBuf::from("/tmp"),
        root.id.clone(),
        "general",
        "second",
        "second",
    );
    let grandchild = index.create_child(
        "proj",
        PathBuf::from("/tmp"),
        second.id.clone(),
        "general",
        "grandchild",
        "grandchild",
    );
    // An unrelated root session is not a child of this root.
    index.create("proj", PathBuf::from("/tmp"));

    let children = index.children(&root.id);
    assert_eq!(
        children
            .iter()
            .map(|info| info.id.as_str())
            .collect::<Vec<_>>(),
        vec![first.id.as_str(), second.id.as_str()]
    );

    let descendants = index.descendants(&root.id);
    assert_eq!(
        descendants
            .iter()
            .map(|(depth, info)| (*depth, info.id.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (1, first.id.as_str()),
            (1, second.id.as_str()),
            (2, grandchild.id.as_str())
        ]
    );
    assert!(index.children("missing").is_empty());
    assert!(index.descendants("missing").is_empty());
}

#[test]
fn a_parent_cycle_is_visited_once() {
    let mut index = SessionIndex::default();
    let a = index.create_child("p", PathBuf::from("/tmp"), "b", "general", "a", "a");
    let b = index.create_child(
        "p",
        PathBuf::from("/tmp"),
        a.id.clone(),
        "general",
        "b",
        "b",
    );
    // a -> b -> a is malformed; the walk must terminate.
    let descendants = index.descendants(&a.id);
    assert_eq!(descendants.len(), 1);
    assert_eq!(descendants[0].0, 1);
    assert_eq!(descendants[0].1.id, b.id);
}
