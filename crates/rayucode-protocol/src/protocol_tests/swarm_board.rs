// Posts, plan proposals and the asking agent are additions. Older and newer
// peers must understand each other without them.

fn board_agent(id: &str, task: &str) -> SwarmPostAgent {
    SwarmPostAgent {
        session_id: id.into(),
        name: Some("fox".into()),
        task: Some(task.into()),
    }
}

#[test]
fn snapshot_carries_posts_and_plan_proposals() {
    let snapshot = ProjectActivitySnapshot {
        plan_proposals: vec![SwarmPlanProposal {
            proposer: board_agent("w2", "Cart"),
            at_ms: 5,
            items: vec![rayucode_plan::PlanItem {
                content: "Add the table".into(),
                status: "queued".into(),
                priority: "high".into(),
                id: "table".into(),
                subsystem: None,
                file_scope: Vec::new(),
                blocked_by: Vec::new(),
                assigned_to: None,
            }],
        }],
        posts: Some(SwarmPosts {
            swarm_id: "s".into(),
            complete: true,
            items: vec![SwarmPost {
                number: 3,
                at_ms: 9,
                kind: "report".into(),
                from: board_agent("w1", "ទំព័រចូល"),
                to: vec![board_agent("main", "Shop")],
                status: Some("ready".into()),
                text: "**Done.**\n\n- one\n- two".into(),
                cut: true,
                ..Default::default()
            }],
        }),
        ..Default::default()
    };
    let line = encode_event(&ServerEvent::ProjectActivitySnapshot {
        id: None,
        snapshot: snapshot.clone(),
    });
    let decoded = parse_event_json(line.trim()).unwrap();
    assert!(matches!(
        decoded,
        ServerEvent::ProjectActivitySnapshot { snapshot: actual, .. } if actual == snapshot
    ));
}

#[test]
fn an_older_server_sends_none_of_the_new_fields() {
    let decoded = parse_event_json(
        r#"{"type":"project_activity_snapshot","snapshot":{"background_tasks":[
            {"task_id":"await:1","tool_name":"swarm_await","session_id":"main","status":"running","is_watcher":true}]}}"#,
    )
    .unwrap();
    let ServerEvent::ProjectActivitySnapshot { snapshot, .. } = decoded else {
        panic!("wrong event");
    };
    assert_eq!(snapshot.posts, None);
    assert!(snapshot.plan_proposals.is_empty());
    assert!(snapshot.background_tasks[0].waiting_for.is_empty());

    let decoded = parse_event_json(
        r#"{"type":"permission_request","session_id":"s","request_id":"r","tool_name":"bash","description":"Run"}"#,
    )
    .unwrap();
    assert!(matches!(
        decoded,
        ServerEvent::PermissionRequest {
            origin_session_id: None,
            ..
        }
    ));
}

#[test]
fn nothing_new_on_the_wire_without_news() {
    let snapshot = serde_json::to_value(ProjectActivitySnapshot::default()).unwrap();
    assert!(snapshot.get("posts").is_none());
    assert!(snapshot.get("plan_proposals").is_none());
    let live = serde_json::to_value(SwarmLiveStatus::default()).unwrap();
    assert!(live.get("tool_target").is_none());
    assert!(live.get("step_ms").is_none());
}
