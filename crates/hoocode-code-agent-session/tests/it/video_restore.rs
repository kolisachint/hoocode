//! A session file that recorded a video model (by hand, or an older build) does not get it
//! back as the chat model.

use std::sync::{Arc, Mutex};

use hoocode_code_agent_session::{
    create_agent_session, AgentSessionServices, BaseTools, CreateAgentSessionOptions,
    StaticResourceLoader,
};
use hoocode_code_models::{AuthLookup, ModelRegistry};
use hoocode_code_session::SessionManager;
use hoocode_code_settings::SettingsManager;

struct AllKeys;

impl AuthLookup for AllKeys {
    fn api_key(&self, _: &str) -> Option<String> {
        Some("k".into())
    }
}

#[test]
fn a_restored_video_model_is_not_selected_for_chat() {
    let dir = tempfile::tempdir().unwrap();
    let services = AgentSessionServices {
        cwd: dir.path().to_path_buf(),
        agent_dir: dir.path().to_path_buf(),
        auth: Arc::new(AllKeys),
        settings: Arc::new(Mutex::new(SettingsManager::in_memory(Default::default()))),
        model_registry: Arc::new(ModelRegistry::in_memory()),
        resource_loader: Arc::new(StaticResourceLoader::default()),
        diagnostics: vec![],
    };
    let mut session = SessionManager::in_memory(dir.path().to_string_lossy());
    session.append_message(
        hoocode_ai_types::Message::User(hoocode_ai_types::UserMessage {
            content: hoocode_ai_types::UserContent::Text("hi".into()),
            timestamp: 0,
        })
        .into(),
    );
    session.append_model_change("magic-hour", "ltx-2.5");
    let restored = session.build_context().model.expect("recorded");
    assert_eq!(restored.model_id, "ltx-2.5");

    let created = create_agent_session(
        &services,
        session,
        CreateAgentSessionOptions {
            base_tools: Some(BaseTools::Override(vec![])),
            ..Default::default()
        },
    );
    let model = created.session.model();
    assert!(!model.is_some_and(|m| m.is_video_only()));
    let message = created.model_fallback_message.expect("says so");
    assert!(
        message.contains("Could not restore model magic-hour/ltx-2.5"),
        "{message}"
    );
}
