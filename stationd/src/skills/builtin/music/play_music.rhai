// Finds a song, an artist or a mood on YouTube Music through yt-resolver
// and plays it on the speaker.
// Asks yt-resolver for a direct link. A resolver that fails or refuses the
// token is marked down, so the next request fails at once.
fn resolve(query) {
    let q = query.sub_string(0, 200);
    let answer = ();
    try {
        answer = http("yt_resolver", "GET", "/resolve", #{ q: q }, ());
    } catch (err) {
        connection_fail("yt_resolver", `${err}`);
        throw "Сервис музыки недоступен";
    }
    let status = answer.status;
    let body = answer.body;
    if status == 404 {
        throw "Не нашла";
    }
    if status == 401 || status == 403 {
        connection_fail("yt_resolver", `HTTP ${status}: the token was refused`);
        throw "Сервис музыки не принял ключ";
    }
    if status == 503 {
        connection_fail("yt_resolver", `HTTP ${status}`);
        throw "Сервис музыки недоступен";
    }
    if status != 200 {
        let error = if type_of(body) == "map" && type_of(body.error) == "string" {
            body.error
        } else {
            ""
        };
        throw `Не получилось включить: HTTP ${status} ${error}`;
    }
    let fits = type_of(body) == "map"
        && type_of(body.url) == "string"
        && type_of(body.title) == "string"
        && (body.artist == () || type_of(body.artist) == "string")
        && (body.duration_s == () || type_of(body.duration_s) == "i64" && body.duration_s >= 0)
        && (body.expires_at == () || type_of(body.expires_at) == "i64");
    if !fits {
        throw "the resolver's answer is unclear";
    }
    if !(body.url.starts_with("https://") || body.url.starts_with("http://")) {
        throw "the resolver gave no web link";
    }
    #{
        // A fresh stream id: a repeated one makes the player resume, not restart.
        id: `stationd-music-${now().unix_ms}`,
        url: body.url,
        title: body.title,
        artist: body.artist,
        duration_s: body.duration_s,
        query: q,
        expires_at: body.expires_at,
        paused: false,
    }
}

// Plays `track` and remembers it as the one playing.
fn start(track) {
    player_play(track.id, track.url, track.title);
    store_set("track", track);
}

let down = connection_error("yt_resolver");
if down != () {
    throw `Сервис музыки недоступен: ${down}`;
}
let query = if type_of(args.query) == "string" { args.query } else { "" };
query.trim();
if query == "" {
    throw "say what to play";
}
let track = resolve(query);
start(track);
#{ playing: track.title, artist: track.artist, duration_s: track.duration_s }
