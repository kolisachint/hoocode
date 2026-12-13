//! App-server client tools (`dynamicTools`): `set_client_tools` adds, replaces and removes the
//! tools a client runs itself, and refuses names that are invalid or taken.

use hoocode_agent_types::ToolOrigin;
use hoocode_code_tool_api::ToolDefinition;

use crate::common::{tool, Harness, HarnessOptions};

fn session() -> Harness {
    Harness::new(HarnessOptions {
        custom_tools: vec![tool("AskUserQuestion", |_| unimplemented!())],
        ..Default::default()
    })
}

fn client_tool(name: &str) -> ToolDefinition {
    let mut t = tool(name, |_| unimplemented!());
    t.origin = ToolOrigin::Client {
        client: "hoomate".into(),
    };
    t
}

fn active(h: &Harness) -> Vec<String> {
    h.session.get_active_tool_names()
}

fn all(h: &Harness) -> Vec<String> {
    h.session
        .get_all_tools()
        .into_iter()
        .map(|t| t.name)
        .collect()
}

#[test]
fn client_tools_are_active_at_once_and_a_new_set_replaces_the_old() {
    let h = session();
    h.session
        .set_client_tools(vec![client_tool("task_start"), client_tool("task_stop")])
        .unwrap();
    for name in ["task_start", "task_stop", "AskUserQuestion"] {
        assert!(active(&h).contains(&name.to_owned()), "{name}");
    }

    h.session
        .set_client_tools(vec![client_tool("task_start")])
        .unwrap();
    assert!(active(&h).contains(&"task_start".to_owned()));
    assert!(!all(&h).contains(&"task_stop".to_owned()));

    h.session.set_client_tools(vec![]).unwrap();
    assert!(!all(&h).contains(&"task_start".to_owned()));
    assert!(active(&h).contains(&"AskUserQuestion".to_owned()));
}

#[test]
fn bad_or_taken_names_are_refused_and_nothing_changes() {
    let h = session();
    h.session
        .set_client_tools(vec![client_tool("task_start")])
        .unwrap();
    let before = all(&h);

    let taken = h
        .session
        .set_client_tools(vec![client_tool("askuserquestion")])
        .unwrap_err();
    assert!(taken.contains("already taken"), "{taken}");
    let twice = h
        .session
        .set_client_tools(vec![client_tool("a"), client_tool("A")])
        .unwrap_err();
    assert!(twice.contains("twice"), "{twice}");
    for bad in ["9lives", "has space", "mcp__x"] {
        let err = h
            .session
            .set_client_tools(vec![client_tool(bad)])
            .unwrap_err();
        assert!(err.contains("not valid"), "{bad}: {err}");
    }
    let not_client = h
        .session
        .set_client_tools(vec![tool("plain", |_| unimplemented!())])
        .unwrap_err();
    assert!(not_client.contains("not a client tool"), "{not_client}");

    assert_eq!(all(&h), before);
}
