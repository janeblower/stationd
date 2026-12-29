// Russian words change endings («спальня», «в спальне»), so words match by
// their first letters; shorter ones are prepositions that fit everything.
let stems = [];
for word in normalize(args.query ?? "").split() {
    if word.len() >= 3 {
        stems.push(word.sub_string(0, 4));
    }
}
let best = 0;
let scored = [];
for e in ha_entities() {
    if args.domain != () && !e.id.starts_with(args.domain + ".") {
        continue;
    }
    let text = normalize(`${e.id} ${e.name} ${e.area}`);
    let score = 0;
    for stem in stems {
        if text.contains(stem) {
            score += 1;
        }
    }
    best = best.max(score);
    scored.push(#{ score: score, line: `${e.id} | ${e.name} | ${e.state} | ${e.area}` });
}
if !stems.is_empty() && best == 0 {
    return #{ found: 0 };
}
let found = scored.filter(|s| s.score == best).map(|s| s.line);
#{ found: found.len(), entities: found.extract(0, 40) }
