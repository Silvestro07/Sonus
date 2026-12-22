"""Sonus' YouTube helper: one warm process instead of starting yt-dlp for every song.

Reads one JSON request per line on stdin, writes one JSON answer per line on stdout, in any order:
  {"id": 1, "op": "resolve", "target": "https://... or ytsearch1:..."}
  {"id": 2, "op": "search", "query": "...", "limit": 25}
  {"id": 3, "op": "download", "target": "...", "folder": "...", "format": "...", "name": "..."}
  {"id": 4, "op": "spotify", "url": "..."}
Usage: python -I sonus_youtube.py <engine folder with the wheels> <deno.exe> <cache folder>
"""
import concurrent.futures
import glob
import html
import json
import os
import re
import subprocess
import sys
import threading
import time

engineDir, denoPath, cacheDir = sys.argv[1:4]


def newestWheels():
    best = {}
    # The updated packages in the user's folder and the ones that came with the app: the newest of each wins
    bundled = os.path.join(os.path.dirname(os.path.abspath(__file__)), "engine")
    for path in glob.glob(os.path.join(engineDir, "*.whl")) + glob.glob(os.path.join(bundled, "*.whl")):
        name, version = os.path.basename(path).split("-")[:2]
        key = tuple(int(part) for part in re.findall(r"\d+", version))
        if name not in best or key > best[name][0]:
            best[name] = (key, path)
    return [path for _, path in best.values()]


sys.path[:0] = newestWheels()
output = sys.stdout
sys.stdout = sys.stderr  # nothing else may write between the answers
outputLock = threading.Lock()


def send(message):
    line = json.dumps(message, separators=(",", ":"))
    with outputLock:
        output.write(line + "\n")
        output.flush()


import yt_dlp  # noqa: E402

SOLVER_LOOP = """
const prepared = new Map();
const encoder = new TextEncoder();
async function answer(line) {
  let result;
  try {
    const request = JSON.parse(line);
    const known = prepared.get(request.key);
    if (!known && !request.player) result = {type: "missing"};
    else {
      result = jsc.default(known
        ? {type: "preprocessed", preprocessed_player: known, requests: request.requests}
        : {type: "player", player: request.player, requests: request.requests, output_preprocessed: true});
      if (result.preprocessed_player) {
        if (prepared.size > 3) prepared.clear();
        prepared.set(request.key, result.preprocessed_player);
        delete result.preprocessed_player;
      }
    }
  } catch (error) { result = {type: "error", error: String(error)}; }
  const bytes = encoder.encode(JSON.stringify(result) + "\\n");
  for (let sent = 0; sent < bytes.length;) sent += await Deno.stdout.write(bytes.subarray(sent));
}
let rest = "";
for await (const part of Deno.stdin.readable.pipeThrough(new TextDecoderStream())) {
  const lines = (rest + part).split("\\n");
  rest = lines.pop();
  for (const line of lines) await answer(line);
}
"""


class Solver:
    """A Deno process without any permission (no files, no network) that stays open between songs."""

    def __init__(self):
        self.lock = threading.Lock()
        self.process = None
        self.known = set()

    def start(self, code):
        self.stop()
        os.makedirs(cacheDir, exist_ok=True)
        script = os.path.join(cacheDir, "solver.js")
        with open(script, "w", encoding="utf-8") as handle:
            handle.write(code)
        flags = subprocess.CREATE_NO_WINDOW if sys.platform == "win32" else 0
        self.process = subprocess.Popen(
            [denoPath, "run", "--ext=js", "--no-prompt", "--no-remote", "--no-lock", "--node-modules-dir=none", "--no-config",
             "--no-npm", "--cached-only", script],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, encoding="utf-8", creationflags=flags)
        self.known = set()

    def stop(self):
        if self.process is not None:
            self.process.kill()
            self.process.wait()
            self.process = None

    def ask(self, code, key, player, requests):
        with self.lock:
            if self.process is None or self.process.poll() is not None:
                self.start(code)
            message = {"key": key, "requests": requests}
            if key not in self.known:
                message["player"] = player
            timer = threading.Timer(25, self.process.kill)  # a stuck solver must not block every song
            timer.start()
            try:
                self.process.stdin.write(json.dumps(message) + "\n")
                self.process.stdin.flush()
                line = self.process.stdout.readline()
            finally:
                timer.cancel()
            if not line:
                self.stop()
                raise RuntimeError("the solver stopped")
            result = json.loads(line)
            if result["type"] == "missing":
                self.known.discard(key)
                raise RuntimeError("the solver forgot the player")
            self.known.add(key)
            return result


solver = Solver()


def keepSolverWarm():
    """Replaces only how yt-dlp talks to Deno. If its internals change, yt-dlp's own (slower) way is used."""
    try:
        from yt_dlp.extractor.youtube.jsc._builtin.deno import DenoJCP
        originalStdin, originalRun = DenoJCP._construct_stdin, DenoJCP._run_js_runtime
    except (ImportError, AttributeError) as error:
        print(f"[helper] warm solver not available: {error}", file=sys.stderr)
        return
    local = threading.local()

    def construct(self, player, preprocessed, requests, /):
        local.data = None if preprocessed else (player, requests)
        return originalStdin(self, player, preprocessed, requests)

    def run(self, stdin, /):
        data, local.data = getattr(local, "data", None), None
        if data is not None:
            try:
                player, requests = data
                code = "\n".join((
                    self._lib_script.code,
                    "function require(name) { const result = (lib?.lib ?? lib)[name]; if (!result) throw `Missing library: ${name}`; return result; }",
                    self._core_script.code, SOLVER_LOOP))
                asked = [{"type": request.type.value, "challenges": request.input.challenges} for request in requests]
                result = solver.ask(code, requests[0].input.player_url, player, asked)
                if result["type"] != "error":
                    return json.dumps(result)
            except Exception as error:
                print(f"[helper] warm solver: {error}", file=sys.stderr)
        return originalRun(self, stdin)

    DenoJCP._construct_stdin, DenoJCP._run_js_runtime = construct, run


keepSolverWarm()


class Log:
    def debug(self, message): pass
    info = debug

    def warning(self, message): print("[yt-dlp]", str(message)[:300], file=sys.stderr)
    error = warning


def options(**extra):
    return {"quiet": True, "noprogress": True, "logger": Log(), "source_address": "0.0.0.0", "noplaylist": True, "cachedir": cacheDir,
            # YouTube sometimes accepts a connection and never answers: ask again soon instead of after 20 s
            "socket_timeout": 6, "extractor_retries": 2,
            "js_runtimes": {"deno": {"path": denoPath}},
            "extractor_args": {"youtube": {"skip": ["hls", "dash", "translated_subs"]}},
            "format": "bestaudio[ext=m4a]/bestaudio/best", **extra}


idle, idleLock = [], threading.Lock()


def extract(target):
    """Instances are reused: YouTube's player and its cookies stay in memory."""
    with idleLock:
        youtube = idle.pop() if idle else None
    youtube = youtube or yt_dlp.YoutubeDL(options())
    info = youtube.extract_info(target, download=False)
    with idleLock:
        idle.append(youtube)
    return info


def firstEntry(info):
    if info.get("entries") is None:
        return info
    entry = next((item for item in info["entries"] if item), None)
    if entry is None:
        raise RuntimeError("no results")
    return entry


def resolve(request):
    info = firstEntry(extract(request["target"]))
    chosen = info if info.get("url") else (info.get("requested_formats") or [{}])[0]
    if not chosen.get("url"):
        raise RuntimeError("no stream")
    now = time.time()
    # YouTube releases most links only some seconds later (available_at). A lighter format is often usable at once:
    # the song starts with that one and moves to the good one when its time comes.
    ready = [item for item in info.get("formats") or [] if item.get("url") and item.get("vcodec") in (None, "none")
             and item.get("acodec") not in (None, "none") and item.get("protocol") in ("https", "http") and (item.get("available_at") or 0) <= now + 0.3]
    quick = max(ready, key=lambda item: item.get("abr") or 0, default=None) if (chosen.get("available_at") or 0) > now + 0.3 else None
    videos = [{"height": int(item["height"]), "url": item["url"], "headers": dict(item.get("http_headers") or {}),
               "codec": item["vcodec"], "fps": item.get("fps") or 0, "size": item.get("filesize") or 0,
               "availableAt": item.get("available_at") or 0}
              for item in info.get("formats") or []
              if item.get("url") and item.get("height") and item.get("vcodec") not in (None, "none")
              and item.get("protocol") in ("https", "http") and item.get("ext") == "mp4"]
    return {"url": chosen["url"], "headers": dict(chosen.get("http_headers") or info.get("http_headers") or {}), "ext": chosen.get("ext") or "",
            "size": chosen.get("filesize") or 0, "duration": float(info.get("duration") or 0), "title": info.get("title") or "",
            "channel": info.get("channel") or info.get("uploader") or "", "videoId": info.get("id") or "",
            "webpageUrl": info.get("webpage_url") or "", "videos": videos, "availableAt": chosen.get("available_at") or 0,
            "quick": quick and {"url": quick["url"], "headers": dict(quick.get("http_headers") or {}), "ext": quick.get("ext") or ""}}


def entryOf(item):
    videoId = item.get("id") or ""
    isVideo = re.fullmatch(r"[\w-]{11}", videoId) is not None
    return {"id": videoId, "title": item.get("title") or "", "channel": item.get("channel") or item.get("uploader") or "",
            "duration": float(item.get("duration") or 0), "views": item.get("view_count"),
            "url": f"https://www.youtube.com/watch?v={videoId}" if isVideo else (item.get("webpage_url") or item.get("url") or "")}


def search(request):
    query = request["query"].strip()
    isUrl = re.match(r"https?://", query, re.IGNORECASE) is not None
    # A mix made by YouTube never ends
    endless = {"playlistend": int(request.get("limit") or 25)} if "list=RD" in query else {}
    with yt_dlp.YoutubeDL(options(extract_flat="in_playlist", noplaylist=False, **endless)) as youtube:
        info = youtube.extract_info(query if isUrl else f"ytsearch{int(request.get('limit') or 25)}:{query}", download=False)
    if info.get("entries") is None:
        return {"playlist": None, "entries": [entryOf(info)]}
    return {"playlist": (info.get("title") or "Playlist") if isUrl else None, "entries": [entryOf(item) for item in info["entries"] if item and item.get("id")]}


def download(request):
    def progress(state):
        total = state.get("total_bytes") or state.get("total_bytes_estimate") or 0
        now = time.monotonic()
        if state["status"] == "downloading" and total and now - progress.last > 0.2:
            progress.last = now
            send({"id": request["id"], "progress": state.get("downloaded_bytes", 0) / total})
    progress.last = 0
    extra = {"outtmpl": os.path.join(request["folder"], request["name"].replace("%", "%%") + ".%(ext)s"), "progress_hooks": [progress]}
    if request.get("format"):
        extra["format"] = request["format"]
    with yt_dlp.YoutubeDL(options(**extra)) as youtube:
        info = firstEntry(youtube.extract_info(request["target"], download=True))
    return {"path": info["requested_downloads"][0]["filepath"], "title": info.get("title") or "", "channel": info.get("channel") or "",
            "duration": float(info.get("duration") or 0), "videoId": info.get("id") or ""}


def spotify(request):
    """A public playlist, album or song: names, lengths and covers. The package is loaded only when needed."""
    from spotify_scraper import SpotifyClient, urls
    kind, _ = urls.parse(request["url"].strip())

    def image(images):
        best = sorted(images or (), key=lambda item: item.width or 0, reverse=True)
        return best[0].url if best else None

    def track(item, albumName="", albumImage=None):
        artists = [artist.name for artist in (item.artists or ()) if artist.name]
        return {"id": item.id or "", "title": item.name or "", "artist": ", ".join(artists), "main_artist": artists[0] if artists else "",
                "album": (item.album.name if item.album else None) or albumName, "duration": (item.duration_ms or 0) / 1000,
                "image": image(item.images) or (image(item.album.images) if item.album else None) or albumImage}

    with SpotifyClient(timeout=20.0) as client:
        if kind == "playlist":
            found = client.get_playlist(request["url"], max_tracks=None)
            tracks = [track(item.track) for item in found.tracks if item.track is not None]
            detail = html.unescape(found.description or "")
        elif kind == "album":
            found = client.get_album(request["url"])
            tracks = [track(item, found.name, image(found.images)) for item in found.tracks]
            detail = ", ".join(artist.name for artist in found.artists)
        elif kind == "track":
            found = client.get_track(request["url"])
            tracks, detail = [track(found)], ""
        else:
            raise RuntimeError("Link non supportato: usa il link di una playlist, di un album o di un brano")
        return {"kind": kind, "name": found.name or "", "detail": detail, "image": tracks[0]["image"] if kind == "track" else image(found.images),
                "tracks": [item for item in tracks if item["title"]]}


OPERATIONS = {"resolve": resolve, "search": search, "download": download, "spotify": spotify, "version": lambda request: {"version": yt_dlp.version.__version__}}


def handle(request):
    try:
        send({"id": request["id"], "ok": OPERATIONS[request["op"]](request)})
    except Exception as error:
        text = re.sub(r"\x1b\[[0-9;]*m", "", str(error))[:500]
        botCheck = "not a bot" in text or "Sign in to confirm" in text
        send({"id": request["id"], "error": text or type(error).__name__, "botCheck": botCheck})


def main():
    send({"ready": yt_dlp.version.__version__})
    # What the user is waiting for never queues behind downloads and preloading
    now, later = concurrent.futures.ThreadPoolExecutor(3), concurrent.futures.ThreadPoolExecutor(2)
    for line in sys.stdin:
        if line.strip():
            request = json.loads(line)
            (later if request.get("later") or request["op"] == "download" else now).submit(handle, request)
    solver.stop()
    os._exit(0)  # Sonus closed: do not wait for pending downloads


main()
