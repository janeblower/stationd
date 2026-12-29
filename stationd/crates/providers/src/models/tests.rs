use wiremock::matchers::{header, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::api::tests::{answering, api};
use crate::preset;

fn read(id: &str, stage: Stage, entries: Value) -> Vec<Model> {
    let entries: Vec<Entry> = serde_json::from_value(entries).unwrap();
    models(preset(id).unwrap(), stage, &entries)
}

fn ids(models: &[Model]) -> Vec<&str> {
    models.iter().map(|m| m.id.as_str()).collect()
}

#[test]
fn openrouter_gives_prices_and_drops_what_cannot_help() {
    let chat = json!(["/api/v1/chat/completions", "/api/v1/messages"]);
    let entry = |id: &str, endpoints: &Value, parameters: Value, mandatory: Value| {
        json!({"id": id, "name": format!("X: {id}"), "context_length": 1_048_576,
            "description": "…", "pricing": {"prompt": "0.00000005", "completion": "0.00000024"},
            "supported_parameters": parameters, "supported_voices": null,
            "endpoints": endpoints, "reasoning": {"mandatory": mandatory}})
    };
    let tools = json!(["max_tokens", "tools", "tool_choice"]);
    let models = read(
        "openrouter",
        Stage::Models,
        json!([
            entry("z-ai/glm-5.3-flash", &chat, tools.clone(), json!(true)),
            entry(
                "deepseek/deepseek-v4.1-flash",
                &chat,
                tools.clone(),
                json!(false)
            ),
            entry("no/tools", &chat, json!(["max_tokens"]), json!(false)),
            entry(
                "only/batch",
                &json!(["/api/v1/batches"]),
                tools,
                json!(false)
            ),
        ]),
    );
    assert_eq!(
        ids(&models),
        ["deepseek/deepseek-v4.1-flash", "z-ai/glm-5.3-flash"]
    );
    let first = &models[0];
    assert!(first.recommended && first.wire.is_none());
    assert_eq!((first.price_in, first.price_out), (Some(0.05), Some(0.24)));
    assert_eq!(first.context, Some(1_048_576));
    assert_eq!(json!(first.extra), json!({"reasoning": {"enabled": false}}));
    assert!(models[1].extra.is_none() && !models[1].hint.is_empty());

    let voices = read(
        "openrouter",
        Stage::Voices,
        json!([{
        "id": "heygen/heygen-voice-1:free", "context_length": 4096,
        "pricing": {"prompt": "0", "completion": "0"}, "supported_parameters": [],
        "supported_voices": ["nadine", "bram"], "endpoints": ["/api/v1/audio/speech"]}]),
    );
    assert_eq!(voices[0].voices, ["nadine", "bram"]);
    assert_eq!((voices[0].price_in, voices[0].context), (None, None));
}

#[test]
fn the_api_of_a_model_is_named_when_it_is_not_the_usual_one() {
    let entry = |id: &str, paths: &[&str]| {
        json!({"id": id, "object": "model", "owned_by": "command-code",
               "context_length": 1_000_000, "supported_endpoints": paths})
    };
    let models = read(
        "commandcode",
        Stage::Models,
        json!([
            entry("claude-sonnet-5-6", &["/messages"]),
            entry(
                "deepseek/deepseek-v4.1-flash",
                &["/chat/completions", "/responses"]
            ),
            entry("zai-org/GLM-5.4", &["/chat/completions"]),
        ]),
    );
    let wires: Vec<_> = models.iter().map(|m| m.wire).collect();
    assert_eq!(wires, [Some(Wire::Messages), None, None]);
    assert_eq!(json!(models[1].extra), json!({"reasoning_effort": "off"}));
    assert!(models[2].extra.is_none(), "nobody said that it may");
}

#[test]
fn mistral_and_anthropic_tell_what_a_model_can() {
    let able = |chat: bool, ears: bool| {
        json!({"completion_chat": chat, "function_calling": chat,
               "audio_transcription": ears, "audio_speech": false})
    };
    let list = json!([
        {"id": "mistral-5-flash", "max_context_length": 262_144,
         "capabilities": able(true, false), "reasoning_efforts": ["none", "high"]},
        {"id": "mistral-embed", "capabilities": able(false, false)},
        {"id": "voxtral-mini-transcribe-3", "capabilities": able(false, true)},
    ]);
    let models = read("mistral", Stage::Models, list.clone());
    assert_eq!(ids(&models), ["mistral-5-flash"]);
    assert_eq!(models[0].context, Some(262_144));
    assert_eq!(json!(models[0].extra), json!({"reasoning_effort": "none"}));
    let ears = read("mistral", Stage::Hearing, list);
    assert_eq!(ids(&ears), ["voxtral-mini-transcribe-3"]);

    let thinking = |off: bool| json!({"thinking": {"supported": true, "types": {"disabled": {"supported": off}}}});
    let models = read(
        "anthropic",
        Stage::Models,
        json!([
            {"type": "model", "id": "claude-opus-5-5", "display_name": "Claude Opus 5.5",
             "max_input_tokens": 1_000_000, "capabilities": thinking(true)},
            {"type": "model", "id": "claude-x", "display_name": "X", "capabilities": thinking(false)},
        ]),
    );
    assert_eq!(
        (&*models[0].name, models[0].context),
        ("Claude Opus 5.5", Some(1_000_000))
    );
    assert_eq!(
        json!(models[0].extra),
        json!({"thinking": {"type": "disabled"}})
    );
    assert!(models[1].extra.is_none());
}

#[test]
fn a_bare_list_is_told_apart_by_names() {
    let groq = json!([
        {"id": "openai/gpt-oss-120b", "active": true, "context_window": 131_072},
        {"id": "gone", "active": false},
        {"id": "whisper-large-v3-turbo", "active": true},
        {"id": "canopylabs/orpheus-v1-english", "active": true},
        {"id": 5}, {},
    ]);
    let models = read("groq", Stage::Models, groq.clone());
    assert_eq!(ids(&models), ["openai/gpt-oss-120b"]);
    assert_eq!(models[0].context, Some(131_072));
    let ears = read("groq", Stage::Hearing, groq);
    assert_eq!(ids(&ears), ["whisper-large-v3-turbo"]);

    let gemini = json!([{"id": "models/gemini-2.5-flash"}, {"id": "models/gemini-embedding-001"},
                        {"id": "models/gemini-3.8-flash"}, {"id": "models/veo-3"}]);
    let models = read("gemini", Stage::Models, gemini);
    assert_eq!(ids(&models), ["gemini-2.5-flash", "gemini-3.8-flash"]);
    assert_eq!(json!(models[0].extra), json!({"reasoning_effort": "none"}));
    assert!(models[1].extra.is_none());

    let own = json!([{"id": "large-v3"}]);
    let ears = read("openai-compatible", Stage::Hearing, own);
    assert_eq!(ids(&ears), ["large-v3"], "better than nothing");
}

#[tokio::test]
async fn lists_are_asked_for_the_way_each_provider_wants() {
    let server = MockServer::start().await;
    let page = json!({"object": "list", "data": [{"id": "x/stt"}]});
    Mock::given(path("/models"))
        .and(query_param("output_modalities", "transcription"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page))
        .mount(&server)
        .await;
    Mock::given(path("/models"))
        .and(query_param("limit", "1000"))
        .and(header("x-api-key", "k3y"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"id": "claude-x"}])))
        .mount(&server)
        .await;
    let ears = list(&api("openrouter", &server), Stage::Hearing)
        .await
        .unwrap();
    assert_eq!(ids(&ears), ["x/stt"]);
    let models = list(&api("anthropic", &server), Stage::Models)
        .await
        .unwrap();
    assert_eq!(ids(&models), ["claude-x"], "a bare array too");

    let nobody = answering(ResponseTemplate::new(404)).await;
    let own = list(&api("openai-compatible", &nobody), Stage::Models).await;
    assert_eq!(own, Ok(Vec::new()), "the model is typed by hand");
    assert!(list(&api("openai", &nobody), Stage::Models).await.is_err());
    let decisions = list(&api("commandcode", &nobody), Stage::Decisions).await;
    assert_eq!(decisions.unwrap()[0].id, "typesafe/jev");
    let empty = answering(ResponseTemplate::new(200).set_body_json(json!({"data": null}))).await;
    let none = list(&api("openai-compatible", &empty), Stage::Models).await;
    assert_eq!(none, Ok(Vec::new()));
}
