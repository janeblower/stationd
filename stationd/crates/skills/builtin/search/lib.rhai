fn tavily(query) {
    let body = #{ query: query, search_depth: "basic", max_results: 5, include_answer: true };
    let r = http("tavily", "POST", "/search", #{}, body);
    // 432 and 433 are Tavily's plan and pay-as-you-go limits.
    switch r.status {
        200 => (),
        401 | 403 => throw "Tavily не принял ключ",
        429 | 432 | 433 => throw "у Tavily закончился лимит",
        _ => throw `Tavily: HTTP ${r.status}`,
    }
    let results = (r.body.results ?? []).map(|x| #{ title: x.title, text: (x.content ?? "").sub_string(0, 500) });
    #{ answer: r.body.answer, results: results }
}

fn ask(source, query) {
    switch source {
        "tavily" => tavily(query),
        "model" => {
            let system = "Найди в интернете ответ на вопрос и изложи найденные факты коротко, по-русски, без ссылок.";
            let model = settings().model;
            #{
                answer: ask_model(#{ model: model, system: system, text: query, max_tokens: 400, timeout_ms: 12000 }),
                source: model.model,
            }
        }
        "alice" => #{ answer: ask_alice("найди в интернете: " + query, 8000), source: "alice" },
    }
}
