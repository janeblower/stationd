"""Resolve a free-text song query to a direct audio stream URL via yt-dlp."""

import concurrent.futures
import hmac
import json
import logging
import os
import threading
import time
from collections import OrderedDict
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

import yt_dlp
from ytmusicapi import YTMusic

TOKEN = os.environ["RESOLVER_TOKEN"].encode()
PORT = int(os.environ.get("PORT", "8080"))
RESOLVE_TIMEOUT = float(os.environ.get("RESOLVE_TIMEOUT", "45"))
CACHE_SIZE = int(os.environ.get("CACHE_SIZE", "256"))
# Drop cached entries this long before googlevideo's own expiry so the
# speaker never gets a URL that dies mid-track.
EXPIRY_MARGIN = int(os.environ.get("EXPIRY_MARGIN", "1800"))
FALLBACK_TTL = 3600
MAX_QUERY_LEN = 200

# m4a/AAC first: the speaker's gstreamer plays it without exotic demuxers.
FORMAT = "bestaudio[ext=m4a]/bestaudio[acodec^=mp4a]/bestaudio/best"

YDL_OPTS = {
    "quiet": True,
    "no_warnings": True,
    "noplaylist": True,
    "socket_timeout": 15,
    "cachedir": False,
}

log = logging.getLogger("resolver")
pool = concurrent.futures.ThreadPoolExecutor(max_workers=4)
cache = OrderedDict()
cache_lock = threading.Lock()


class NotFound(Exception):
    pass


def music_search(query):
    # The unfiltered search leads with YouTube Music's "Top result"; the
    # songs-only tab often ranks covers above the original.
    for r in YTMusic().search(query):
        if r.get("videoId") and r.get("resultType") in ("song", "video"):
            return r["videoId"]
    return None


def youtube_search(query):
    opts = dict(YDL_OPTS, extract_flat=True, playlistend=1)
    with yt_dlp.YoutubeDL(opts) as ydl:
        info = ydl.extract_info("ytsearch1:" + query, download=False)
    entries = info.get("entries") or []
    return entries[0].get("id") if entries else None


def resolve(query):
    vid = music_search(query) or youtube_search(query)
    if not vid:
        raise NotFound(query)
    with yt_dlp.YoutubeDL(dict(YDL_OPTS, format=FORMAT)) as ydl:
        info = ydl.extract_info(
            "https://music.youtube.com/watch?v=" + vid, download=False
        )
    url = info["url"]
    expire = parse_qs(urlparse(url).query).get("expire", [None])[0]
    expires_at = int(expire) if expire else int(time.time()) + FALLBACK_TTL
    artist = (
        info.get("artist")
        or ", ".join(info.get("artists") or [])
        or info.get("creator")
        or (info.get("uploader") or "").removesuffix(" - Topic")
    )
    return {
        "url": url,
        "title": info.get("track") or info.get("title"),
        "artist": artist,
        "duration_s": info.get("duration"),
        "expires_at": expires_at,
        "id": vid,
        "ext": info.get("ext"),
        "acodec": info.get("acodec"),
    }


def cached_resolve(query):
    key = " ".join(query.lower().split())
    now = time.time()
    with cache_lock:
        hit = cache.get(key)
        if hit and hit["expires_at"] - EXPIRY_MARGIN > now:
            cache.move_to_end(key)
            return hit, True
    result = pool.submit(resolve, query).result(timeout=RESOLVE_TIMEOUT)
    with cache_lock:
        cache[key] = result
        while len(cache) > CACHE_SIZE:
            cache.popitem(last=False)
    return result, False


class Handler(BaseHTTPRequestHandler):
    def reply(self, code, body):
        data = json.dumps(body, ensure_ascii=False).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def authorized(self):
        got = self.headers.get("Authorization", "").encode()
        return hmac.compare_digest(got, b"Bearer " + TOKEN)

    def do_GET(self):
        u = urlparse(self.path)
        if u.path == "/healthz":
            return self.reply(200, {"ok": True})
        if u.path != "/resolve":
            return self.reply(404, {"error": "not found"})
        if not self.authorized():
            return self.reply(401, {"error": "unauthorized"})
        q = (parse_qs(u.query).get("q") or [""])[0].strip()
        if not q or len(q) > MAX_QUERY_LEN:
            return self.reply(400, {"error": "q is required, max %d chars" % MAX_QUERY_LEN})
        start = time.monotonic()
        try:
            result, hit = cached_resolve(q)
        except NotFound:
            return self.reply(404, {"error": "nothing found"})
        except concurrent.futures.TimeoutError:
            return self.reply(504, {"error": "resolve timed out"})
        except Exception as e:
            log.exception("resolve %r failed", q)
            return self.reply(502, {"error": str(e)[:300]})
        log.info("resolve %r -> %s cache=%s %.1fs", q, result["id"], hit,
                 time.monotonic() - start)
        self.reply(200, result)

    def log_message(self, fmt, *args):
        pass


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(message)s")
    log.info("yt-dlp %s listening on :%d", yt_dlp.version.__version__, PORT)
    ThreadingHTTPServer(("", PORT), Handler).serve_forever()
