// Finds entities by room or name words and/or domain. Russian words change
// endings («спальня», «в спальне»), so words match by their first letters;
// shorter words are prepositions that would match everything.
fn norm(text) {
    let out = text.to_lower();
    out.replace("ё", "е");
    out
}

fn text(value) {
    if type_of(value) == "string" { value } else { "" }
}

let query = text(args.query);
let domain = text(args.domain);
let stems = [];
for word in norm(query).split() {
    if word.len() >= 3 {
        stems.push(word.sub_string(0, 4));
    }
}
let prefix = domain + ".";
let entities = [];
let scores = [];
let best = 0;
for e in ha_entities() {
    if domain != "" && !e.id.starts_with(prefix) {
        continue;
    }
    let haystack = norm(e.id + " " + e.name + " " + e.area);
    let score = 0;
    for stem in stems {
        if haystack.contains(stem) {
            score += 1;
        }
    }
    entities.push(e);
    scores.push(score);
    best = best.max(score);
}
if !stems.is_empty() && best == 0 {
    return #{ found: 0 };
}
let matches = [];
for i in 0..entities.len() {
    if scores[i] == best {
        let e = entities[i];
        matches.push(`${e.id} | ${e.name} | ${e.state} | ${e.area}`);
    }
}
let shown = if matches.len() > 40 { matches.extract(0, 40) } else { matches };
#{ found: matches.len(), entities: shown }
