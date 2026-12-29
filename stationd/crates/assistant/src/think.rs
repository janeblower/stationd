//! From the words of the user to the words of an answer: rules, Alice, and the
//! user's own models with their tools.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::join_all;
use serde_json::{Value, json};
use stationd_core::{Category, ProviderError};
use stationd_helpers::lock;
use stationd_helpers::text::normalize;
use stationd_providers::fallback::{Chain, ChainError};
use stationd_providers::{
    ChatMessage, Completion, FunctionCall, ModelRoute, Role, ToolCall, Usage,
};
use stationd_skills::{Hit, Route, ToolSet};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::brain::{Ctx, keyed, words};
use crate::clips::{all_fillers, fillers};
use crate::config::Who;
use crate::dialog::{speakable, system_prompt, time_note};
use crate::router::{self, CHAT, decide};
use crate::sentences::Splitter;
use crate::speak::{answering, signature, voices};
use crate::tone::Style;
use crate::turns::{Answerer, StepStage};

/// Find a device, then switch it, then speak.
const MAX_TOOL_ROUNDS: usize = 3;
/// How long an answer may stay silent before a filler.
const WATCHDOG: Duration = Duration::from_millis(1_200);
const ALICE_WITHIN: Duration = Duration::from_secs(6);
/// Said when the model twice claims an action without calling a tool.
pub(crate) const NOT_DONE: &str = "Не получилось это сделать.";
/// Said when there is nothing to tell but that it is done.
pub(crate) const DONE: &str = "Готово.";
const CLAIM_CORRECTION: &str = "Ты сообщила о действии, но не вызвала инструмент, поэтому \
                                ничего не сделано. Вызови нужный инструмент сейчас или \
                                честно скажи, что сделать это не можешь.";

/// An answer as it was said.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Thought {
    pub text: String,
    pub by: Answerer,
}

/// Answers `user`, each sentence sent to `to` as soon as it is written, and
/// remembers the exchange. The next model is asked only while nothing has been
/// said: one that breaks off later leaves its answer cut short.
pub(crate) async fn think(
    c: Ctx<'_>,
    user: &str,
    style: &Style,
    to: mpsc::UnboundedSender<String>,
) -> Result<Thought, ChainError> {
    let set = c.b.skills.set();
    // A whisper is not interrupted by a filler in a full voice.
    let mouth = Mouth::new(c, to, c.b.manner.whispers(style.whisper));
    let route = match by_rule(c, &set, user, &mouth).await {
        Ruled::Answered(thought) => return Ok(thought),
        Ruled::Route(route) => route,
    };
    let mut talk = Talk {
        c,
        set: &set,
        user,
        style,
        mouth: &mouth,
        routes: route.map(|r| vec![r]),
        plan: None,
        acted: false,
    };
    let answer = watched(talk.answer(), || {
        mouth.fill(Category::Generic);
    });
    let mut thought = answer.await?;
    if let Some(filler) = lock(&mouth.state).filler.take() {
        thought.text = format!("{filler} {}", thought.text).trim_end().to_owned();
    }
    let steps = talk.plan.map(Plan::steps).unwrap_or_default();
    let mut dialog = lock(&c.b.dialog);
    dialog.remember(user, &steps, &thought.text, Instant::now());
    Ok(thought)
}

/// Runs `work`; when it takes longer than [`WATCHDOG`], calls `alarm` and waits
/// on.
async fn watched<T>(work: impl Future<Output = T>, alarm: impl FnOnce()) -> T {
    tokio::pin!(work);
    tokio::select! {
        out = &mut work => return out,
        () = tokio::time::sleep(WATCHDOG) => alarm(),
    }
    work.await
}

enum Ruled {
    Answered(Thought),
    /// The model answers, along the route of the first rule that matched.
    Route(Option<String>),
}

/// Same words may have several rules: when the tool of one is not on offer or
/// fails, the next one is tried.
async fn by_rule(c: Ctx<'_>, set: &Arc<ToolSet>, user: &str, mouth: &Mouth<'_>) -> Ruled {
    let words = normalize(user);
    let own = c.live.router.rules.iter();
    let rules = own.chain(set.rules()).chain([&*router::TIME]);
    let mut route = None;
    for hit in rules.filter_map(|r| r.hit(&words)) {
        let Hit {
            route: to,
            tool,
            args,
            say,
        } = hit;
        route = route.or(to);
        let Some(tool) = tool else { break };
        if !set.offers(&tool) {
            continue;
        }
        let call = called(&tool, &args);
        let result = run(c, set, &call).await;
        if result.is_err() {
            continue;
        }
        let mut said = Vec::new();
        mouth.say(&mut said, say.as_deref().unwrap_or(DONE));
        let thought = Thought {
            text: said.join(" "),
            by: Answerer::Rule,
        };
        let steps = steps(call, result);
        let mut dialog = lock(&c.b.dialog);
        dialog.remember(user, &steps, &thought.text, Instant::now());
        return Ruled::Answered(thought);
    }
    Ruled::Route(route)
}

fn called(tool: &str, args: &Value) -> ToolCall {
    ToolCall {
        id: "call_0".into(),
        kind: "function".into(),
        function: FunctionCall {
            name: tool.to_owned(),
            arguments: args.to_string(),
        },
    }
}

/// A call stationd made itself, as the model would have made it.
fn steps(call: ToolCall, result: Result<String, String>) -> Vec<ChatMessage> {
    let result = ChatMessage::tool_result(call.id.clone(), told(result));
    vec![ChatMessage::calling("", vec![call]), result]
}

/// What the model is told of a tool's result.
fn told(result: Result<String, String>) -> String {
    result.unwrap_or_else(|err| json!({ "error": err }).to_string())
}

async fn run(c: Ctx<'_>, set: &Arc<ToolSet>, call: &ToolCall) -> Result<String, String> {
    let FunctionCall { name, arguments } = &call.function;
    let began = Instant::now();
    let args = match arguments.trim() {
        "" => Ok(json!({})),
        args => serde_json::from_str(args).map_err(|e| format!("arguments: {e}")),
    };
    let result = match args {
        Ok(args) => set.run(name, args).await,
        Err(err) => Err(err),
    };
    let (Ok(text) | Err(text)) = &result;
    let title = format!("{name}{arguments}");
    c.trace.step(StepStage::Tool, &title, began, text);
    result
}

/// The way of an answer to the speaker: at most one filler, and only before
/// anything else is said.
struct Mouth<'a> {
    c: Ctx<'a>,
    to: mpsc::UnboundedSender<String>,
    /// Says no fillers.
    quiet: bool,
    state: Mutex<Spoken>,
}

#[derive(Default)]
struct Spoken {
    started: bool,
    filler: Option<String>,
    /// The filler, until the next sentence is checked against it.
    echo: Option<String>,
}

impl<'a> Mouth<'a> {
    fn new(c: Ctx<'a>, to: mpsc::UnboundedSender<String>, quiet: bool) -> Self {
        Self {
            c,
            to,
            quiet: quiet || !c.live.config.fillers.enabled,
            state: Mutex::default(),
        }
    }

    fn say(&self, said: &mut Vec<String>, sentence: &str) {
        let mut state = lock(&self.state);
        let sentence = match state.echo.take() {
            Some(filler) => {
                let known = all_fillers(&self.c.live.config);
                fresh_part(&filler, &known, sentence)
            }
            None => sentence.to_owned(),
        };
        let sentence = speakable(&sentence);
        if !sentence.is_empty() {
            state.started = true;
            let _ = self.to.send(sentence.clone());
            said.push(sentence);
        }
    }

    /// Says a filler that has a clip in the voice of the answer, unless
    /// something was said already.
    fn fill(&self, category: Category) -> Option<String> {
        let mut state = lock(&self.state);
        if state.started || self.quiet {
            return None;
        }
        let Ctx { b, live, .. } = self.c;
        let order = voices(live, &b.cloud, false);
        let (_, who) = answering(live, &order)?;
        let voice = signature(live, who);
        let text = b.clips.pick(&voice, &fillers(&live.config, category))?;
        *state = Spoken {
            started: true,
            filler: Some(text.clone()),
            echo: Some(text.clone()),
        };
        let _ = self.to.send(text.clone());
        Some(text)
    }
}

/// `sentence` without the start that only repeats the `filler` just said:
/// another filler, as «Сейчас поищу» after «Ищу», or the same first word, as in
/// «Включаю …» after «Включаю».
fn fresh_part(filler: &str, known: &[String], sentence: &str) -> String {
    let is_filler = |s: &str| known.iter().any(|k| words(k) == words(s));
    // Short sentences come joined, so a filler may lead a longer piece.
    let sentence = match sentence.split_once(['.', '!', '…']) {
        Some((head, rest)) if is_filler(head) => rest.trim(),
        None if is_filler(sentence) => "",
        _ => sentence,
    };
    let (before, now) = (words(filler), words(sentence));
    if now.is_empty() || now.first() != before.first() {
        return sentence.to_owned();
    }
    if now == before {
        return String::new();
    }
    let rest = sentence
        .trim_start_matches(char::is_alphanumeric)
        .trim_start_matches(|c: char| !c.is_alphanumeric() && c != '«' && c != '"');
    let mut chars = rest.chars();
    let first = chars.next().into_iter().flat_map(char::to_uppercase);
    first.chain(chars).collect()
}

/// What the models are asked. One conversation for all of them, so that a model
/// taking over sees the tools already run and does not switch a light twice.
struct Plan {
    tools: Vec<Value>,
    messages: Vec<ChatMessage>,
    /// Where the turn begins in `messages`.
    start: usize,
    /// The call made before any model was asked.
    before: Vec<ChatMessage>,
}

impl Plan {
    fn steps(mut self) -> Vec<ChatMessage> {
        self.before.extend(self.messages.drain(self.start..));
        self.before
    }
}

/// How a round with a model ended.
enum Round {
    /// It has the results of its tools to look at.
    Again,
    /// It claimed what it did not do, and was told so.
    Claimed,
    Over,
}

/// One phrase no rule answered.
struct Talk<'a> {
    c: Ctx<'a>,
    set: &'a Arc<ToolSet>,
    user: &'a str,
    style: &'a Style,
    mouth: &'a Mouth<'a>,
    /// None before the decision models were asked.
    routes: Option<Vec<String>>,
    /// Made when the first model is asked: Alice needs none.
    plan: Option<Plan>,
    /// A model called a tool: Alice could do the same once more.
    acted: bool,
}

impl<'a> Talk<'a> {
    async fn answer(&mut self) -> Result<Thought, ChainError> {
        let c = self.c;
        let mut order = keyed(c.live.chains(&c.b.cloud).models, ModelRoute::key);
        if !matches!(order.first(), Some((_, Who::Alice))) {
            let routes = self.routes().await;
            if c.live.router.asks_alice(&routes) {
                order.sort_by_key(|(_, who)| *who != Who::Alice);
            }
        }
        let mut chain = Chain::new(order, c.live.engines.cooldowns());
        while let Some(who) = chain.next() {
            let began = Instant::now();
            let (answer, by) = match who {
                Who::Alice if self.acted => continue,
                Who::Alice => (self.alice().await.map(|text| (text, None)), Answerer::Alice),
                Who::Route(route) => (self.model(&route).await, Answerer::Model),
                Who::Local => continue,
            };
            match answer {
                Ok((text, usage)) => {
                    let ok = chain.done(());
                    let (trace, stage) = (c.trace, StepStage::Model);
                    trace.asked(stage, &ok.route, began, &text, usage, &ok.failures);
                    return Ok(Thought { text, by });
                }
                Err(err) => chain.failed(err),
            }
        }
        let err = chain.give_up();
        c.trace.note(&format!("models: {err}"));
        Err(err)
    }

    async fn routes(&mut self) -> Vec<String> {
        if self.routes.is_none() {
            self.routes = Some(decide(self.c, self.set, self.user).await);
        }
        self.routes.clone().unwrap_or_default()
    }

    /// Alice acts herself; what she declines is left as it was for the next.
    async fn alice(&mut self) -> Result<String, ProviderError> {
        let reply = self.c.b.cloud.ask(self.user, true, ALICE_WITHIN).await?;
        let mut said = Vec::new();
        match reply.failed {
            Some(why) => self.mouth.say(&mut said, &why),
            None => {
                let mut splitter = Splitter::default();
                let mut sentences = splitter.push(&reply.text);
                sentences.extend(splitter.finish());
                for sentence in sentences {
                    self.mouth.say(&mut said, &sentence);
                }
            }
        }
        if said.is_empty() && !reply.played {
            self.mouth.say(&mut said, DONE);
        }
        Ok(said.join(" "))
    }

    async fn model(&mut self, r: &ModelRoute) -> Result<(String, Option<Usage>), ProviderError> {
        if self.plan.is_none() {
            self.plan = Some(self.make_plan().await);
        }
        let mut said = Vec::new();
        let mut usage: Option<Usage> = None;
        let mut corrected = false;
        for round in 0..=MAX_TOOL_ROUNDS {
            let last = round == MAX_TOOL_ROUNDS;
            match self.round(r, last, corrected, &mut said, &mut usage).await {
                Ok(Round::Again) => {}
                Ok(Round::Claimed) => corrected = true,
                Ok(Round::Over) => break,
                Err(err) if said.is_empty() => return Err(err),
                Err(err) => {
                    let key = r.key();
                    self.c.trace.note(&format!("{key} broke off: {err}"));
                    break;
                }
            }
        }
        match said.is_empty() {
            true => Err(ProviderError::BadResponse("no answer".into())),
            false => Ok((said.join(" "), usage)),
        }
    }

    async fn make_plan(&mut self) -> Plan {
        let routes = self.routes().await;
        let route = merged(self.set, &routes);
        // A route whose skills offer nothing now gets every tool; one with no
        // skills gets none.
        let mut skills = route.as_ref().map(|r| &r.skills[..]);
        let mut tools = self.set.definitions(skills);
        if tools.is_empty() && skills.is_some_and(|s| !s.is_empty()) {
            skills = None;
            tools = self.set.definitions(None);
        }
        if routes.len() == 1 {
            self.fill_for(route.as_ref(), &tools);
        }
        let call = route.as_ref().and_then(|r| r.call.as_deref());
        let (found, before) = self.look_up(call).await;
        if found.is_some() {
            // With the result in hand the model only has to answer.
            tools.clear();
        }
        let now = self.c.live.now();
        let system = std::iter::once(system_prompt(&self.c.live.config.prompt, &now))
            .chain(self.set.prompts(skills))
            .chain(found)
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut dialog = lock(&self.c.b.dialog);
        let mut messages = dialog.messages(system, self.user, Instant::now());
        if let Some(last) = messages.last_mut() {
            last.content.push_str(&time_note(&now));
            for hint in self.style.hints() {
                last.content.push_str(&format!(" ({hint})"));
            }
        }
        Plan {
            tools,
            start: messages.len(),
            messages,
            before,
        }
    }

    /// Music and searches are slow to begin: the filler need not wait for the
    /// model to pick the tool.
    fn fill_for(&self, route: Option<&Route>, tools: &[Value]) {
        let call = route.and_then(|r| r.call.as_deref());
        let names = tools.iter().filter_map(|t| t["function"]["name"].as_str());
        let slow = call
            .into_iter()
            .chain(names)
            .map(|tool| self.set.filler(tool))
            .find(|c| matches!(c, Category::Search | Category::Music));
        if let Some(category) = slow {
            self.mouth.fill(category);
        }
    }

    /// Runs the tool of a route on the user's words: its result for the system
    /// prompt, unless it failed, and the call for the history.
    async fn look_up(&self, tool: Option<&str>) -> (Option<String>, Vec<ChatMessage>) {
        let Some(tool) = tool.filter(|t| self.set.offers(t)) else {
            return (None, Vec::new());
        };
        let call = called(tool, &json!({ "query": self.user }));
        let result = run(self.c, self.set, &call).await;
        let found = result.as_ref().ok().map(|result| {
            format!(
                "Результат {tool} по запросу пользователя уже получен, ответь по нему \
                 коротко: {result}"
            )
        });
        (found, steps(call, result))
    }

    async fn round(
        &mut self,
        r: &ModelRoute,
        last: bool,
        corrected: bool,
        said: &mut Vec<String>,
        usage: &mut Option<Usage>,
    ) -> Result<Round, ProviderError> {
        let Some(plan) = &mut self.plan else {
            return Ok(Round::Over);
        };
        // Without tools the last round has to answer in words.
        let offered = if last { &[][..] } else { &plan.tools[..] };
        let mut hearing = Hearing {
            mouth: self.mouth,
            said,
            splitter: Splitter::default(),
            guarding: !offered.is_empty() && !self.acted,
            held: Vec::new(),
        };
        let engines = &self.c.live.engines;
        let mut on_text = |text: &str| hearing.push(text);
        let mut done = engines
            .chat(r, &plan.messages, offered, &mut on_text)
            .await?;
        let held = hearing.finish();
        if let Some(spent) = done.usage {
            *usage = Some(usage.unwrap_or_default() + spent);
        }
        if done.cut {
            self.c
                .trace
                .note(&format!("{} hit its token limit", r.key()));
        }
        if !held.is_empty() && done.tool_calls.is_empty() {
            return Ok(self.claimed(&held, corrected, said));
        }
        for sentence in &held {
            self.mouth.say(said, sentence);
        }
        if done.tool_calls.is_empty() || last {
            return Ok(Round::Over);
        }
        number(&mut done);
        if self.use_tools(done).await {
            self.mouth.say(said, DONE);
            return Ok(Round::Over);
        }
        Ok(Round::Again)
    }

    /// Nothing was done: the model has one chance to do it or to say so.
    fn claimed(&mut self, held: &[String], corrected: bool, said: &mut Vec<String>) -> Round {
        let held = held.join(" ");
        self.c.trace.note(&format!("claimed: {held}"));
        let Some(plan) = self.plan.as_mut().filter(|_| !corrected) else {
            self.mouth.say(said, NOT_DONE);
            return Round::Over;
        };
        plan.messages.push(ChatMessage::new(Role::Assistant, held));
        let correction = ChatMessage::new(Role::User, CLAIM_CORRECTION);
        plan.messages.push(correction);
        Round::Claimed
    }

    /// Runs the tools the model asked for, all at once, and adds the calls and
    /// their results to the conversation. True when nothing is left to tell.
    async fn use_tools(&mut self, done: Completion) -> bool {
        self.acted = true;
        let calls = done.tool_calls;
        let names = calls.iter().map(|c| c.function.name.as_str());
        let slow = names.map(|n| self.set.filler(n));
        let filler = slow
            .filter(|c| *c != Category::None)
            .find_map(|c| self.mouth.fill(c));
        // The model sees that it said the filler, and does not say it again.
        let text = match done.text.trim() {
            "" => filler.unwrap_or_default(),
            _ => done.text,
        };
        let results = join_all(calls.iter().map(|call| run(self.c, self.set, call))).await;
        let mut both = calls.iter().zip(&results);
        let settled = both.all(|(c, r)| r.is_ok() && self.set.settles(&c.function.name));
        let replies: Vec<ChatMessage> = calls
            .iter()
            .zip(results)
            .map(|(c, r)| ChatMessage::tool_result(c.id.clone(), told(r)))
            .collect();
        if let Some(plan) = &mut self.plan {
            plan.messages.push(ChatMessage::calling(text, calls));
            plan.messages.extend(replies);
        }
        settled
    }
}

/// The routes as one; `None`, for want of any known, offers every tool.
fn merged(set: &ToolSet, routes: &[String]) -> Option<Route> {
    let known = |id: &String| match id == CHAT.0 {
        true => Some(Route::default()),
        false => set.routes().get(id).cloned(),
    };
    let mut routes = routes.iter().filter_map(known);
    let first = routes.next()?;
    Some(routes.fold(first, |mut all, route| {
        all.skills.extend(route.skills);
        all.skills.sort();
        all.skills.dedup();
        Route { call: None, ..all }
    }))
}

/// Some models leave the ids of calls out.
fn number(done: &mut Completion) {
    for (n, call) in done.tool_calls.iter_mut().enumerate() {
        if call.id.is_empty() {
            call.id = format!("call_{n}");
        }
    }
}

/// Sends the text of one round on by sentences. An answer that claims an action
/// before any tool was called is held back.
struct Hearing<'a> {
    mouth: &'a Mouth<'a>,
    said: &'a mut Vec<String>,
    splitter: Splitter,
    guarding: bool,
    held: Vec<String>,
}

impl Hearing<'_> {
    fn push(&mut self, text: &str) {
        for sentence in self.splitter.push(text) {
            self.take(sentence);
        }
    }

    /// The rest is said now, so that it plays while the tools run.
    fn finish(mut self) -> Vec<String> {
        if let Some(rest) = std::mem::take(&mut self.splitter).finish() {
            self.take(rest);
        }
        self.held
    }

    fn take(&mut self, sentence: String) {
        let claims = self.guarding && self.said.is_empty() && claims_action(&sentence);
        if claims || !self.held.is_empty() {
            self.held.push(sentence);
        } else {
            self.mouth.say(self.said, &sentence);
        }
    }
}

/// Whether `sentence` reports something done, as «Готово» or «Поставила
/// будильник» do.
fn claims_action(sentence: &str) -> bool {
    const CLAIMS: [&str; 24] = [
        "готово",
        "поставила",
        "поставлю",
        "ставлю",
        "установила",
        "завела",
        "включаю",
        "включила",
        "выключаю",
        "выключила",
        "остановила",
        "останавливаю",
        "возобновляю",
        "продолжаю",
        "удалила",
        "отменила",
        "добавила",
        "убрала",
        "сделала",
        "запустила",
        "поставлен",
        "установлен",
        "включен",
        "выключен",
    ];
    let words = words(&sentence.replace(['ё', 'Ё'], "е"));
    words.iter().any(|w| CLAIMS.contains(&w.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brain::Brain;
    use crate::testing::Fakes;
    use crate::trace::Trace;
    use stationd_cloud::Reply;
    use stationd_core::Pcm;
    use stationd_providers::Answer;
    use stationd_providers::testing::Asked;
    use stationd_skills::testing::Fake;

    fn says(text: &str) -> Result<Completion, ProviderError> {
        Ok(Completion {
            text: text.into(),
            ..Completion::default()
        })
    }

    fn calls(text: &str, tools: &[&str]) -> Result<Completion, ProviderError> {
        let call = |tool: &&str| ToolCall {
            id: String::new(),
            ..called(tool, &json!({}))
        };
        Ok(Completion {
            text: text.into(),
            tool_calls: tools.iter().map(call).collect(),
            ..Completion::default()
        })
    }

    fn alice(text: &str) -> Result<Reply, ProviderError> {
        Ok(Reply {
            text: text.into(),
            ..Reply::default()
        })
    }

    fn declined() -> Result<Reply, ProviderError> {
        Err(ProviderError::Declined("она такого не умеет".into()))
    }

    fn picks(route: &str) -> Result<Answer, ProviderError> {
        Ok(Answer::Choice {
            route: route.into(),
            confidence: 0.9,
            probabilities: Vec::new(),
        })
    }

    /// Two models, then Alice, and the tools `light` of the route `home` and
    /// `search` of the route `lookup`, which runs it at once.
    fn with_tools() -> Fakes {
        let mut fakes = Fakes::new(
            "think",
            json!({
                "models": [{"provider": "p", "model": "a"}, {"provider": "p", "model": "b"}],
                "router": {"models": [{"provider": "p", "model": "decider"}]},
            }),
        );
        let mut search = Fake::new("search", Ok("В Москве снег"));
        search.filler = Category::Search;
        fakes.tools = vec![Fake::new("light", Ok(r#"{"ok":true}"#)), search];
        let route = |skill: &str, call: Option<&str>| Route {
            about: skill.into(),
            skills: vec![skill.into()],
            call: call.map(str::to_owned),
        };
        fakes.routes = [
            ("home".into(), route("light", None)),
            ("lookup".into(), route("search", Some("search"))),
            ("gone".into(), route("nothing", None)),
        ]
        .into();
        fakes
    }

    /// Clips of `texts` in the voice of the answers.
    fn voiced(b: &Brain, texts: &[&str]) {
        let live = b.live();
        let order = voices(&live, &b.cloud, false);
        let voice = signature(&live, &order[0].1);
        let pcm = Pcm {
            rate: 8_000,
            samples: vec![1],
        };
        for text in texts {
            b.clips.keep(&voice, text, &pcm).unwrap();
        }
    }

    async fn answer(
        b: &Brain,
        user: &str,
        style: &Style,
    ) -> (Vec<String>, Result<Thought, ChainError>) {
        let live = b.live();
        let trace = Trace::new(None, Answerer::Model);
        let c = Ctx {
            b,
            live: &live,
            trace: &trace,
        };
        let (to, mut sentences) = mpsc::unbounded_channel();
        let thought = think(c, user, style, to).await;
        let mut said = Vec::new();
        while let Some(sentence) = sentences.recv().await {
            said.push(sentence);
        }
        (said, thought)
    }

    async fn talk(fakes: &mut Fakes, user: &str) -> (Vec<String>, Result<Thought, ChainError>) {
        let b = fakes.brain().await;
        answer(&b, user, &Style::default()).await
    }

    /// The model, the messages and the names of the tools of each chat.
    fn chats(fakes: &Fakes) -> Vec<(String, Vec<ChatMessage>, Vec<String>)> {
        let name = |t: &Value| t["function"]["name"].as_str().unwrap().to_owned();
        let chats = fakes.engines_sent().into_iter().filter_map(|a| match a {
            Asked::Chat {
                route,
                messages,
                tools,
            } => Some((route.model, messages, tools.iter().map(name).collect())),
            _ => None,
        });
        chats.collect()
    }

    #[tokio::test]
    async fn a_rule_answers_without_a_model_until_every_tool_of_it_failed() {
        let mut fakes = Fakes::new(
            "rules",
            json!({"models": [{"provider": "p", "model": "a"}]}),
        );
        fakes.tools = vec![
            Fake::new("pause", Err("ничего не играет")),
            Fake::new("stop", Ok("ok")),
        ];
        for (tool, say) in [("absent", "А."), ("pause", "Б."), ("stop", "Остановила.")]
        {
            fakes.rule(json!({"match": "^стоп$", "tool": tool, "say": say, "route": "music"}));
        }
        let (said, thought) = talk(&mut fakes, "Стоп!").await;
        assert_eq!(said, ["Остановила."]);
        assert_eq!(thought.unwrap().by, Answerer::Rule);
        assert!(fakes.engines_sent().is_empty());

        fakes.tools = vec![Fake::new("pause", Err("ничего не играет"))];
        fakes.rule(json!({"match": "^стоп$", "tool": "pause", "say": "Б."}));
        fakes.engines.chat = [says("Нечего останавливать.")].into();
        let (said, thought) = talk(&mut fakes, "стоп").await;
        assert_eq!(said, ["Нечего останавливать."]);
        assert_eq!(thought.unwrap().by, Answerer::Model);
    }

    #[tokio::test]
    async fn the_rules_of_the_config_come_first_and_may_only_pick_a_route() {
        let mut fakes = with_tools();
        let rule = json!({"match": "свет", "route": "home"});
        let config = json!({"models": [{"provider": "p", "model": "a"}],
            "router": {"rules": [rule], "models": [{"provider": "p", "model": "decider"}]}});
        fakes.configure(config);
        fakes.rule(json!({"match": "свет", "tool": "light", "say": "Нет."}));
        fakes.engines.chat = [says("Да.")].into();
        talk(&mut fakes, "что со светом").await.1.unwrap();
        assert_eq!(chats(&fakes)[0].2, ["light"]);
        assert_eq!(fakes.engines_sent().len(), 1, "no decision model was asked");
    }

    #[tokio::test]
    async fn a_route_narrows_the_tools() {
        for (picked, tools) in [
            (picks("home"), vec!["light"]),
            (picks("chat"), vec![]),
            (picks("gone"), vec!["light", "search"]),
            (Ok(Answer::Refusal), vec!["light", "search"]),
            (Err(ProviderError::Timeout), vec!["light", "search"]),
        ] {
            let mut fakes = with_tools();
            fakes.engines.decide = [picked].into();
            fakes.engines.chat = [says("Ответ.")].into();
            talk(&mut fakes, "вопрос").await.1.unwrap();
            assert_eq!(chats(&fakes)[0].2, tools);
        }
    }

    #[tokio::test]
    async fn a_route_with_a_call_runs_it_first_and_the_model_only_answers() {
        let mut fakes = with_tools();
        fakes.engines.decide = [picks("lookup")].into();
        fakes.engines.chat = [says("Сейчас поищу. Снег.")].into();
        let b = fakes.brain().await;
        voiced(&b, &["Ищу."]);
        let (said, thought) = answer(&b, "что за окном", &Style::default()).await;
        assert_eq!(said, ["Ищу.", "Снег."], "one announcement is enough");
        assert_eq!(thought.unwrap().text, "Ищу. Снег.");
        let (_, messages, tools) = &chats(&fakes)[0];
        assert!(tools.is_empty() && messages[0].content.contains("В Москве снег"));

        let history = lock(&b.dialog).messages(String::new(), "", Instant::now());
        let called = &history[2].tool_calls[0].function;
        assert_eq!(called.arguments, r#"{"query":"что за окном"}"#);
    }

    #[tokio::test]
    async fn a_model_taking_over_sees_the_tools_run_and_alice_is_not_asked_after_them() {
        let mut fakes = with_tools();
        fakes.tools[0].settles = false;
        fakes.engines.chat = [
            calls("", &["light"]),
            Err(ProviderError::Timeout),
            Err(ProviderError::Timeout),
        ]
        .into();
        fakes.cloud.ask = [alice("Включила.")].into();
        let runs = fakes.tools[0].runs.clone();
        let (said, thought) = talk(&mut fakes, "включи свет").await;
        assert!(said.is_empty() && thought.is_err());
        assert_eq!(lock(&runs).len(), 1);
        assert!(fakes.cloud_sent().is_empty(), "she could switch it twice");
        let (model, messages, _) = &chats(&fakes)[2];
        assert_eq!(model, "b");
        assert_eq!(messages.last().unwrap().role, Role::Tool);
    }

    #[tokio::test]
    async fn the_last_round_offers_no_tools_so_that_the_model_answers() {
        let mut fakes = with_tools();
        let call = || calls("", &["search"]);
        fakes.engines.chat = [call(), call(), call(), says("Снег.")].into();
        let (said, _) = talk(&mut fakes, "вопрос").await;
        assert_eq!(said, ["Снег."]);
        let offered: Vec<bool> = chats(&fakes).iter().map(|c| !c.2.is_empty()).collect();
        assert_eq!(offered, [true, true, true, false]);
    }

    #[tokio::test]
    async fn only_good_results_of_settling_tools_end_the_turn() {
        let mut settling = with_tools();
        settling.tools[0].settles = true;
        settling.engines.chat = [calls("", &["light"])].into();
        assert_eq!(talk(&mut settling, "включи свет").await.0, [DONE]);
        assert_eq!(chats(&settling).len(), 1);

        let mut mixed = with_tools();
        mixed.tools[0].settles = true;
        mixed.engines.chat = [calls("", &["light", "search"]), says("Снег.")].into();
        assert_eq!(talk(&mut mixed, "свет и снег").await.0, ["Снег."]);
    }

    #[tokio::test]
    async fn a_claimed_action_without_a_tool_is_held_back_and_asked_for_again() {
        let mut fakes = with_tools();
        fakes.engines.chat = [
            says("Включила свет."),
            calls("", &["light"]),
            says("Включила свет."),
        ]
        .into();
        assert_eq!(talk(&mut fakes, "свет").await.0, ["Включила свет."]);
        let chats = chats(&fakes);
        let correction = chats[1].1.last().unwrap();
        assert_eq!(correction.content, CLAIM_CORRECTION);

        let mut twice = with_tools();
        twice.engines.chat = [says("Готово."), says("Включила свет.")].into();
        assert_eq!(talk(&mut twice, "свет").await.0, [NOT_DONE]);

        let mut plain = with_tools();
        plain.engines.decide = [picks("chat")].into();
        plain.engines.chat = [says("Свечу включила зима.")].into();
        assert_eq!(talk(&mut plain, "стих").await.0, ["Свечу включила зима."]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_answer_gets_one_filler_and_a_whispered_one_none() {
        let quiet = std::future::pending::<()>();
        assert!(
            tokio::time::timeout(WATCHDOG * 2, watched(quiet, || {}))
                .await
                .is_err()
        );

        let mut fakes = with_tools();
        let b = fakes.brain().await;
        voiced(&b, &["Секунду.", "Ищу."]);
        let live = b.live();
        let trace = Trace::new(None, Answerer::Model);
        let c = Ctx {
            b: &b,
            live: &live,
            trace: &trace,
        };
        let (to, mut heard) = mpsc::unbounded_channel();
        let mouth = Mouth::new(c, to.clone(), false);
        assert_eq!(mouth.fill(Category::Music), None, "nothing is voiced");
        assert_eq!(mouth.fill(Category::Generic).as_deref(), Some("Секунду."));
        assert_eq!(mouth.fill(Category::Search), None, "one is enough");
        assert_eq!(Mouth::new(c, to, true).fill(Category::Generic), None);
        assert_eq!(heard.recv().await.as_deref(), Some("Секунду."));
    }

    #[test]
    fn what_repeats_the_filler_is_left_out() {
        let known = ["Ищу.", "Сейчас поищу.", "Включаю."].map(String::from);
        let fresh = |filler, sentence| fresh_part(filler, &known, sentence);
        assert_eq!(fresh("Включаю.", "Включаю «Кино»."), "«Кино».");
        assert_eq!(fresh("Включаю.", "Включаю."), "");
        assert_eq!(fresh("Ищу.", "Сейчас поищу. Снег."), "Снег.");
        assert_eq!(fresh("Ищу.", "Сейчас поищу"), "");
        assert_eq!(fresh("Ищу.", "Снег. Ищу."), "Снег. Ищу.");
    }

    #[tokio::test]
    async fn alice_put_first_answers_alone_and_hands_over_what_she_declines() {
        let config = json!({
            "models": [{"provider": "alice", "model": "alice"}, {"provider": "p", "model": "a"}],
            "router": {"models": [{"provider": "p", "model": "decider"}]},
        });
        let mut fakes = with_tools();
        fakes.configure(config);
        fakes.cloud.ask = [alice("Сейчас 13:45.")].into();
        let (said, thought) = talk(&mut fakes, "который час").await;
        assert_eq!(
            (said, thought.unwrap().by),
            (vec!["Сейчас 13:45.".into()], Answerer::Alice)
        );
        assert!(fakes.engines_sent().is_empty(), "not even a decision model");

        fakes.cloud.ask = [declined()].into();
        fakes.engines.chat = [says("Не знаю.")].into();
        assert_eq!(talk(&mut fakes, "который час").await.0, ["Не знаю."]);

        let half = Reply {
            text: "Поставила.".into(),
            failed: Some("Таймер поставить не вышло.".into()),
            played: false,
        };
        fakes.cloud.ask = [Ok(half)].into();
        let (said, _) = talk(&mut fakes, "поставь таймер").await;
        assert_eq!(said, ["Таймер поставить не вышло."]);
    }

    #[tokio::test]
    async fn a_route_may_ask_alice_first_and_once() {
        let config = json!({
            "models": [{"provider": "p", "model": "a"}],
            "router": {"models": [{"provider": "p", "model": "decider"}], "alice_first": ["home"]},
        });
        let mut fakes = with_tools();
        fakes.configure(config);
        fakes.engines.decide = [picks("home")].into();
        fakes.cloud.ask = [alice("Включила.")].into();
        assert_eq!(talk(&mut fakes, "свет").await.0, ["Включила."]);

        fakes.engines.decide = [picks("chat")].into();
        fakes.engines.chat = [says("Привет!")].into();
        assert_eq!(talk(&mut fakes, "привет").await.0, ["Привет!"]);
        assert!(fakes.cloud_sent().is_empty());

        fakes.engines.decide = [picks("home")].into();
        fakes.cloud.ask = [declined(), alice("Ещё раз.")].into();
        assert!(talk(&mut fakes, "свет").await.1.is_err());
        assert_eq!(fakes.cloud_sent().len(), 1);
    }

    #[tokio::test]
    async fn a_hint_reaches_the_model_but_not_the_history_nor_does_a_failed_turn() {
        let mut fakes = with_tools();
        let failed = || Err(ProviderError::Timeout);
        fakes.engines.chat = [failed(), failed(), says("Коротко."), says("Ещё.")].into();
        let b = fakes.brain().await;
        let noisy = Style {
            noisy: true,
            ..Style::default()
        };
        assert!(answer(&b, "первый", &noisy).await.1.is_err());
        answer(&b, "второй", &noisy).await.1.unwrap();
        answer(&b, "третий", &Style::default()).await.1.unwrap();
        let chats = chats(&fakes);
        let last = |n: usize| chats[n].1.last().unwrap().content.clone();
        assert!(last(2).contains("Вокруг шумно"), "{}", last(2));
        let said: Vec<&str> = chats[3].1[1..3]
            .iter()
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(said, ["второй", "Коротко."]);
    }
}
