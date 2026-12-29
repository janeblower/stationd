//! Models that choose instead of talking.

use reqwest::Method;
use serde_json::{Value, json};
use stationd_core::ProviderError;
use stationd_helpers::text::cut;

use crate::Answer;
use crate::api::{Api, bad, json as ask};

const SHOWN: usize = 300;

/// Asks `model` the `question` about `state`.
pub(crate) async fn decide(
    api: &Api,
    model: &str,
    state: &str,
    question: &Value,
) -> Result<Answer, ProviderError> {
    let Some(decisions) = api.preset.decisions else {
        return Err(bad("the provider has no decision models"));
    };
    let body = json!({"model": model, "state": state, "questions": {"route": question}});
    let answer = ask(api.request(Method::POST, decisions.path).json(&body)).await?;
    let answer = &answer["answers"]["route"];
    if answer["type"] == "refusal" {
        return Ok(Answer::Refusal);
    }
    let (Some(route), Some(confidence)) =
        (answer["choice"].as_str(), answer["confidence"].as_f64())
    else {
        let shown = cut(&answer.to_string(), SHOWN);
        return Err(bad(format!("unexpected decision: {shown}")));
    };
    let probabilities = answer["probabilities"].as_object().into_iter().flatten();
    Ok(Answer::Choice {
        route: route.to_owned(),
        confidence,
        probabilities: probabilities
            .filter_map(|(route, p)| Some((route.clone(), p.as_f64()?)))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{body_partial_json, header, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::api::tests::{answering, api};

    #[tokio::test]
    async fn a_decision_is_a_choice_or_a_refusal() {
        let server = MockServer::start().await;
        let question = json!({"type": "choice", "criteria": {"home": "дом"}});
        let sent = json!({"model": "m", "state": "включи свет", "questions": {"route": question}});
        let chosen = json!({"answers": {"route": {
            "type": "choice", "choice": "home", "confidence": 0.93,
            "probabilities": {"home": 0.93, "chat": 0.07}}}});
        Mock::given(path("/decisions"))
            .and(header("authorization", "Bearer k3y"))
            .and(body_partial_json(sent))
            .respond_with(ResponseTemplate::new(200).set_body_json(chosen))
            .mount(&server)
            .await;
        let api_ = api("openrouter", &server);
        let answer = decide(&api_, "m", "включи свет", &question).await.unwrap();
        let expected = Answer::Choice {
            route: "home".into(),
            confidence: 0.93,
            probabilities: vec![("chat".into(), 0.07), ("home".into(), 0.93)],
        };
        assert_eq!(answer, expected);

        let refused = json!({"answers": {"route": {"type": "refusal"}}});
        let server = answering(ResponseTemplate::new(200).set_body_json(refused)).await;
        let api_ = api("commandcode", &server);
        let answer = decide(&api_, "m", "x", &question).await;
        assert_eq!(answer, Ok(Answer::Refusal));
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests[0].url.path(), "/systemone");
    }
}
