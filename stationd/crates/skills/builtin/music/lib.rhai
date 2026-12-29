// Asks yt-resolver for a direct link.
fn resolve(query) {
    let q = query.sub_string(0, 200);
    let answer = ();
    try {
        answer = http("yt_resolver", "GET", "/resolve", #{ q: q }, ());
    } catch {
        throw "Сервис музыки недоступен";
    }
    let body = answer.body;
    switch answer.status {
        200 => (),
        404 => throw "Не нашла",
        401 | 403 => throw "Сервис музыки не принял ключ",
        503 => throw "Сервис музыки недоступен",
        _ => {
            let why = if type_of(body) == "map" { body.error ?? "" } else { "" };
            throw `Не получилось включить: HTTP ${answer.status} ${why}`;
        }
    }
    if type_of(body) != "map" || type_of(body.url) != "string" || type_of(body.title) != "string" {
        throw "the resolver's answer is unclear";
    }
    if !(body.url.starts_with("https://") || body.url.starts_with("http://")) {
        throw "the resolver gave no web link";
    }
    #{
        url: body.url,
        title: body.title,
        artist: body.artist,
        duration_s: body.duration_s,
        query: q,
        expires_at: body.expires_at,
    }
}

// The same id goes on from the offset; a fresh one starts anew.
fn start(track, offset_ms) {
    player_play(track.id, track.url, track.title, offset_ms);
    store_set("track", track);
}

fn fresh_id() {
    `stationd-music-${now().unix_ms}`
}
