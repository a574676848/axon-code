use axon_config::{AxonConfig, ModelConfig, ProviderConfig};

use super::super::{
    run_model_routing::select_run_model,
    run_thread_store::{PreparedRunSession, ResumedSessionFacts},
};
use super::*;

/*
 * 恢复会话时的模型与思考强度：
 *
 * - 会话仍在运行（最近一轮 Active）时，沿用最近一轮的选择；
 * - 会话已收口（完成、中断、失败）时，从配置重新起步，不继承历史；
 * - 本轮显式下发永远最高优先。
 *
 * 模型按**名称**（路由键）找回，不按上游 id：id 会随上游改名变化，名称才是用户
 * 选中的那一条。
 */

#[test]
fn running_session_continues_with_latest_turn_model() {
    let mut config = current_config();
    config
        .models
        .push(model("historical-model", "historical-model-id"));

    let previous = prepared_session(true, Some("historical-model"), None);
    let effective = resumed_command(&resume_command(None), Some(&previous), &config).unwrap();

    assert_eq!(effective.model.as_deref(), Some("historical-model"));
    let selected = select_run_model(&effective, &config).unwrap();
    assert_eq!(selected.name, "historical-model");
    // 运行侧读的就是这一份 ModelConfig：预算与压缩阈值都取它的 context_window。
    assert_eq!(selected.context_window, 999_000);
}

#[test]
fn running_session_resolves_model_by_name_not_upstream_id() {
    let mut config = current_config();
    // 名称不变、上游 id 已经换过一轮：按 id 恢复会找不到，按名称必须找回。
    config
        .models
        .push(model("deepseek-v4.1-flash", "deepseek-flash"));

    let previous = prepared_session(true, Some("deepseek-v4.1-flash"), None);
    let effective = resumed_command(&resume_command(None), Some(&previous), &config).unwrap();

    assert_eq!(effective.model.as_deref(), Some("deepseek-v4.1-flash"));
    assert_eq!(
        select_run_model(&effective, &config).unwrap().id,
        "deepseek-flash"
    );
}

#[test]
fn ended_session_starts_from_config_default_model() {
    let mut config = current_config();
    config
        .models
        .push(model("historical-model", "historical-model-id"));

    // 上一轮已经收口：模型与强度都不再沿用。
    let previous = prepared_session(false, Some("historical-model"), Some("xhigh"));
    let effective = resumed_command(&resume_command(None), Some(&previous), &config).unwrap();

    assert_eq!(effective.model, None);
    assert_eq!(effective.reasoning_effort, None);
    let selected = select_run_model(&effective, &config).unwrap();
    assert_eq!(selected.name, config.agent.default_model);
    assert_eq!(
        resolve_run_reasoning_effort(&effective, &config),
        config.agent.reasoning_effort
    );
}

#[test]
fn running_session_keeps_latest_effort() {
    let config = current_config();
    let previous = prepared_session(true, Some("current-model"), Some("xhigh"));

    let effective = resumed_command(&resume_command(None), Some(&previous), &config).unwrap();

    assert_eq!(
        resolve_run_reasoning_effort(&effective, &config),
        "xhigh",
        "运行中的会话按上一轮的强度续写"
    );
}

#[test]
fn explicit_model_and_effort_beat_recorded_choices() {
    let mut config = current_config();
    config
        .models
        .push(model("historical-model", "historical-model-id"));

    let previous = prepared_session(true, Some("historical-model"), Some("xhigh"));
    let mut command = resume_command(Some("current-model"));
    command.reasoning_effort = Some("low".to_owned());

    let effective = resumed_command(&command, Some(&previous), &config).unwrap();

    assert_eq!(effective.model.as_deref(), Some("current-model"));
    assert_eq!(resolve_run_reasoning_effort(&effective, &config), "low");
}

#[test]
fn recording_without_metadata_falls_back_to_config() {
    let config = current_config();
    // 旧轮次没有这两个字段：运行中也不做推断，直接用配置。
    let previous = prepared_session(true, None, None);

    let effective = resumed_command(&resume_command(None), Some(&previous), &config).unwrap();

    assert_eq!(effective.model, None);
    assert_eq!(
        resolve_run_reasoning_effort(&effective, &config),
        config.agent.reasoning_effort
    );
}

#[test]
fn recorded_model_missing_or_disabled_falls_back_to_config() {
    let mut config = current_config();
    config
        .models
        .push(model("historical-model", "historical-model-id"));
    config.models.push(ModelConfig {
        name: "stopped-model".to_owned(),
        id: "stopped-model-id".to_owned(),
        provider: "stopped-provider".to_owned(),
        ..ModelConfig::default()
    });
    let mut stopped_provider = ProviderConfig::new(
        "stopped-provider",
        "openai-chatcompletions",
        "https://stopped.invalid/v1",
    );
    stopped_provider.enabled = false;
    config.providers.push(stopped_provider);

    for name in ["removed-model", "stopped-model"] {
        let previous = prepared_session(true, Some(name), None);
        let effective = resumed_command(&resume_command(None), Some(&previous), &config).unwrap();
        assert_eq!(effective.model, None, "{name} 不该被沿用");
    }
}

#[test]
fn recorded_effort_outside_current_values_falls_back_to_config() {
    let config = current_config();
    let previous = prepared_session(true, Some("current-model"), Some("ultra"));

    let effective = resumed_command(&resume_command(None), Some(&previous), &config).unwrap();

    assert_eq!(
        resolve_run_reasoning_effort(&effective, &config),
        config.agent.reasoning_effort,
        "记录里的强度已不是合法取值时按配置走"
    );
}

fn prepared_session(
    running: bool,
    model_name: Option<&str>,
    reasoning_effort: Option<&str>,
) -> PreparedRunSession {
    PreparedRunSession {
        facts: ResumedSessionFacts {
            thread_id: "historical-session".to_owned(),
            parent_session_id: None,
            cwd: None,
            running,
            model_name: model_name.map(ToOwned::to_owned),
            reasoning_effort: reasoning_effort.map(ToOwned::to_owned),
        },
        model_history_json: "[]".to_owned(),
    }
}

fn resume_command(model: Option<&str>) -> RunCommand {
    RunCommand {
        prompt: "继续处理".to_owned(),
        model: model.map(ToOwned::to_owned),
        reasoning_effort: None,
        format: Some(OutputFormat::Json),
        continue_last: true,
        session: Some("historical-session".to_owned()),
        run_session_id: None,
        file: Vec::new(),
        timeout: None,
        tool: Vec::new(),
    }
}

fn model(name: &str, id: &str) -> ModelConfig {
    ModelConfig {
        name: name.to_owned(),
        id: id.to_owned(),
        provider: "current-provider".to_owned(),
        context_window: 999_000,
        ..ModelConfig::default()
    }
}

fn current_config() -> AxonConfig {
    let mut config = AxonConfig::default();
    config.providers.push(ProviderConfig::new(
        "current-provider",
        "openai-chatcompletions",
        "https://provider.invalid/v1",
    ));
    config.models.push(ModelConfig {
        name: "current-model".to_owned(),
        id: "current-model-id".to_owned(),
        provider: "current-provider".to_owned(),
        context_window: 128_000,
        ..ModelConfig::default()
    });
    config.agent.default_model = "current-model".to_owned();
    config
}
