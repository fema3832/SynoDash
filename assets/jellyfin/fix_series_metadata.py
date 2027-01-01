#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
Univerzális sorozat + film átnevező és NFO metadata / kép generátor
Jellyfin / Kodi / tinyMediaManager / MediaElch kompatibilisen.

Nem kell benne sorozatonként vagy filmenként semmit átírni: a sorozatot a mappa
nevéből (scene release névből vagy "Show Name (Year)" névből) ismeri fel, letölti
a TVmaze adatait, és ha van, a magyar Wikipédia epizódlistájából a magyar
epizódcímeket. A filmeket a mappanévből ismeri fel IMDb alapján, és ha van,
a magyar Wikipédiáról veszi a magyar címet és a leírást. Utána átnevezi a
mappákat és fájlokat, valamint opcionálisan NFO fájlokat, borítót és
epizódképeket készít.

Használat (először mindig dry-run, semmit nem módosít):
  python fix_series_metadata.py                         # SOROZATOK + FILMEK mindent
  python fix_series_metadata.py "SOROZATOK/Hannibal..."  # csak egy sorozat
  python fix_series_metadata.py "FILMEK/Frozen.2013..."  # csak egy film
  python fix_series_metadata.py --apply
  python fix_series_metadata.py --apply --nfo --images
  python fix_series_metadata.py --apply --nfo --images "FILMEK/Frozen.2013..."

Csak az új / még nem kész tételek feldolgozása (a már kész mappákhoz és a
meglévő NFO-khoz nem nyúl):
  python fix_series_metadata.py --apply --nfo --images --only-new

Kézi felülírás, ha a mappanévből nem találná el:
  python fix_series_metadata.py "SOROZATOK/valami" --tvmaze-id 194
  python fix_series_metadata.py "SOROZATOK/valami" --title "Show Name" --year 2013
  python fix_series_metadata.py "FILMEK/valami" --imdb-id tt2294629

Jellyfin automatikus könyvtár-frissítés (csak ha tényleg változott valami):
  python fix_series_metadata.py --apply --nfo --images ^
      --jellyfin-url http://192.0.2.10:8096 --jellyfin-api-key XXXX
  # vagy környezeti változóként: JELLYFIN_URL, JELLYFIN_API_KEY
  # vagy jellyfin_config.json a script mellé: {"url": "...", "api_key": "..."}

Visszavonás:
  python fix_series_metadata.py --undo

A script csak átnevez (nem töröl és nem módosít videót). Az átnevezéseket és a
generált fájlokat a rename_log.json-ba logolja, amiből a --undo visszaállítja.
A letöltött metadata cache a metadata_cache/ mappában sorozatonként/filmenként
tárolódik.
"""

from __future__ import annotations

import argparse
import html
import http.cookiejar
import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
from datetime import datetime
from difflib import SequenceMatcher
from pathlib import Path

if hasattr(sys.stdout, "reconfigure"):
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")

SCRIPT_DIR = Path(__file__).resolve().parent
LIBRARY_ROOT = Path(os.environ.get("JELLYFIN_LIBRARY_ROOT", str(SCRIPT_DIR))).expanduser()
CACHE_DIR = Path(os.environ.get("JELLYFIN_CACHE_DIR", str(SCRIPT_DIR / "metadata_cache"))).expanduser()
LOG_FILE = Path(os.environ.get("JELLYFIN_RENAME_LOG", str(SCRIPT_DIR / "rename_log.json"))).expanduser()
JELLYFIN_CONFIG_FILE = SCRIPT_DIR / "jellyfin_config.json"
LEGACY_AVATAR_CACHE = SCRIPT_DIR / "avatar_metadata_cache.json"
LEGACY_AVATAR_LOG = SCRIPT_DIR / "avatar_rename_log.json"
LIBRARY_DIR = LIBRARY_ROOT / "SOROZATOK"
MOVIES_DIR = LIBRARY_ROOT / "FILMEK"
QB_ENV_FILE = Path(os.environ.get("QB_ENV_FILE", str(SCRIPT_DIR / "qbittorrent.env"))).expanduser()

USER_AGENT = "SeriesMetadataFixer/2.0 (local script)"
TVMAZE_SEARCH_URL = "https://api.tvmaze.com/search/shows?q="
TVMAZE_SHOW_URL = "https://api.tvmaze.com/shows/{id}?embed=episodes"
TVMAZE_CAST_URL = "https://api.tvmaze.com/shows/{id}/cast"
HU_WIKI_API = "https://hu.wikipedia.org/w/api.php"
EN_WIKI_API = "https://en.wikipedia.org/w/api.php"
IMDB_SUGGEST_URL = "https://v3.sg.media-imdb.com/suggestion/x/{query}.json"
WIKIDATA_API = "https://www.wikidata.org/w/api.php"
_WIKI_BLOCK_UNTIL = 0.0
_WIKI_LAST_CALL = 0.0
WIKI_MIN_INTERVAL = 1.5  # másodperc a Wikimedia kérések között (429 elkerülése)
CAST_VERSION = 4  # növeld, ha a cast parser javul -> a régi cache-ek automatikusan frissülnek
_CHANGED = False  # True, ha a futás során tényleges fájl/mappa módosítás történt


def mark_changed() -> None:
    global _CHANGED
    _CHANGED = True
IMDB_HEADERS = {
    "User-Agent": (
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 "
        "(KHTML, like Gecko) Chrome/124.0 Safari/537.36"
    ),
    "Accept-Language": "hu-HU,hu;q=0.9,en;q=0.8",
}

VIDEO_EXTS = {".mkv", ".mp4", ".avi", ".m4v", ".mov", ".wmv"}

# filmes mappákban ezeket a mappákat/fájlneveket nem tekintjük főfilmnek
EXTRA_DIR_NAMES = {
    "sample", "samples", "minta", "extras", "extra", "featurettes", "featurette",
    "behind the scenes", "deleted scenes", "interviews", "trailers", "trailer",
    "other", "others", "subs", "kepek", "képek",
}
SAMPLE_RE = re.compile(r"(?:^|[ ._\-])sample(?:[ ._\-]|$)", re.IGNORECASE)
HU_MONTHS = {
    "január": 1, "február": 2, "március": 3, "április": 4, "május": 5,
    "június": 6, "július": 7, "augusztus": 8, "szeptember": 9, "október": 10,
    "november": 11, "december": 12,
}
EN_MONTHS = {
    "january": 1, "february": 2, "march": 3, "april": 4, "may": 5,
    "june": 6, "july": 7, "august": 8, "september": 9, "october": 10,
    "november": 11, "december": 12,
}

EP_RE = re.compile(r"[Ss](\d{1,2})[ ._-]*[Ee](\d{1,2})((?:[-][Ee]?\d{1,2})*)")
SEASON_DIR_RE = re.compile(
    r"(?:^|[ ._\-])(?:"
    r"[Ss](\d{1,2})(?:[ ._\-]|$)"
    r"|Season[ ._\-]?(\d{1,2})(?:[ ._\-]|$)"
    r"|(?:Évad|Evad)[ ._\-]?(\d{1,2})(?:[ ._\-]|$)"
    r"|(\d{1,2})\s*\.?\s*(?:évad|evad)(?:[ ._\-]|$)"
    r")",
    re.IGNORECASE,
)
MULTI_PART_RE = re.compile(r"^(.*?), Part (\d+)(?::.*)?$")

# scene release tokenek, amiknél a mappanév végét le kell vágni
SCENE_TOKEN_RE = re.compile(
    r"^(?:"
    r"complete|proper|repack|internal|limited|remastered|uncut|"
    r"season(?:s)?|s\d{1,2}(?:e\d{1,3})?(?:-s?\d{1,2})?(?:-?e\d{1,3})?|"
    r"2160p|1080p|1080i|720p|576p|480p|4k|uhd|hdr|hdr10|dv|dolby|remux|"
    r"bdrip|brrip|bluray|blu-ray|web-?dl|web-?rip|web|hdtv|dvdrip|hdrip|dvd|"
    r"x264|x265|h264|h265|hevc|avc|10bit|8bit|"
    r"dts|dts-hd|aac|ac3|dd5|ddp|ddp5|truehd|atmos|flac|"
    r"hun|eng"
    r")(?:-.*)?$"
)

HU_ORDINALS = {
    "első": 1, "második": 2, "harmadik": 3, "negyedik": 4, "ötödik": 5,
    "hatodik": 6, "hetedik": 7, "nyolcadik": 8, "kilencedik": 9, "tizedik": 10,
    "tizenegyedik": 11, "tizenkettedik": 12, "tizenharmadik": 13,
    "tizennegyedik": 14, "tizenötödik": 15, "tizenhatodik": 16,
    "tizenhetedik": 17, "tizennyolcadik": 18, "tizenkilencedik": 19,
    "huszadik": 20, "huszonegyedik": 21, "huszonkettedik": 22,
    "huszonharmadik": 23, "huszonnegyedik": 24, "huszonötödik": 25,
    "harmincadik": 30,
}


# --------------------------------------------------------------------------- #
# HTTP / metadata
# --------------------------------------------------------------------------- #

def http_get(url: str, timeout: int = 40, headers: dict | None = None, retries: int = 2) -> bytes:
    h = {"User-Agent": USER_AGENT}
    if headers:
        h.update(headers)
    last_exc = None
    for attempt in range(retries + 1):
        try:
            req = urllib.request.Request(url, headers=h)
            with urllib.request.urlopen(req, timeout=timeout) as r:
                return r.read()
        except urllib.error.HTTPError as exc:
            last_exc = exc
            if exc.code == 429 and attempt < retries:
                try:
                    wait = int(exc.headers.get("Retry-After") or 0)
                except (TypeError, ValueError):
                    wait = 0
                time.sleep(min(wait or 3 * (attempt + 1), 20))
                continue
            raise
    raise last_exc


def get_json(url: str, headers: dict | None = None, retries: int = 2):
    return json.loads(http_get(url, headers=headers, retries=retries).decode("utf-8"))


def clean_html(text: str | None) -> str:
    if not text:
        return ""
    text = re.sub(r"<br\s*/?>", "\n", text, flags=re.I)
    text = re.sub(r"</p\s*>", "\n\n", text, flags=re.I)
    text = re.sub(r"<[^>]+>", "", text)
    text = html.unescape(text)
    text = re.sub(r"[ \t]+", " ", text)
    text = re.sub(r"\n{3,}", "\n\n", text)
    return text.strip()


def clean_wiki(text: str) -> str:
    text = re.sub(r"<ref[^>]*/>", "", text)
    text = re.sub(r"<ref.*?</ref>", "", text, flags=re.S)
    text = re.sub(r"\{\{[^{}]*\}\}", "", text)
    text = re.sub(r"\[\[[^\]|]*\|([^\]]*)\]\]", r"\1", text)
    text = re.sub(r"\[\[([^\]]*)\]\]", r"\1", text)
    text = text.replace("'''", "").replace("''", "")
    text = re.sub(r"\s+", " ", text)
    return text.strip()


def wiki_get_json(url: str, tries: int = 5):
    """Wikimedia API kérés lassítással, 429 kezeléssel és rövid kényszerszünettel."""
    global _WIKI_BLOCK_UNTIL, _WIKI_LAST_CALL
    if time.time() < _WIKI_BLOCK_UNTIL:
        raise RuntimeError("Wikipédia/Wikidata átmenetileg kihagyva (korábbi 429)")
    gap = WIKI_MIN_INTERVAL - (time.time() - _WIKI_LAST_CALL)
    if gap > 0:
        time.sleep(gap)
    last_exc = None
    for attempt in range(tries):
        _WIKI_LAST_CALL = time.time()
        try:
            return get_json(url, retries=0)
        except urllib.error.HTTPError as exc:
            last_exc = exc
            if exc.code == 429 and attempt < tries - 1:
                try:
                    wait = float(exc.headers.get("Retry-After") or 0)
                except (TypeError, ValueError):
                    wait = 0
                time.sleep(min(max(wait + 0.7, 2.0 + attempt), 12))
                continue
            if exc.code == 429:
                _WIKI_BLOCK_UNTIL = time.time() + 20
            raise
    raise last_exc


def wiki_api(params: dict, api: str = HU_WIKI_API):
    params = dict(params, format="json", formatversion="2")
    return wiki_get_json(api + "?" + urllib.parse.urlencode(params))


def wikidata_api(params: dict):
    params = dict(params, format="json")
    return wiki_get_json(WIKIDATA_API + "?" + urllib.parse.urlencode(params))


def wikidata_sitelinks(imdb_id: str | None) -> dict[str, str]:
    """IMDb ID -> {"hu": magyar wikicím, "en": angol wikicím} a Wikidata alapján.

    Hálózati/429 hiba esetén kivételt dob, hogy a hívó tudja: később újra kell próbálni.
    """
    if not imdb_id:
        return {}
    d = wikidata_api({
        "action": "query",
        "list": "search",
        "srsearch": f"haswbstatement:P345={imdb_id}",
        "srlimit": 1,
    })
    hits = d.get("query", {}).get("search", [])
    if not hits:
        return {}
    qid = hits[0]["title"]
    ent = wikidata_api({
        "action": "wbgetentities",
        "ids": qid,
        "props": "sitelinks",
        "sitefilter": "huwiki|enwiki",
    })
    sl = ent.get("entities", {}).get(qid, {}).get("sitelinks", {})
    out: dict[str, str] = {}
    if (sl.get("huwiki") or {}).get("title"):
        out["hu"] = sl["huwiki"]["title"]
    if (sl.get("enwiki") or {}).get("title"):
        out["en"] = sl["enwiki"]["title"]
    return out


def wiki_search(query: str, api: str = HU_WIKI_API) -> list[str]:
    data = wiki_api({
        "action": "query",
        "list": "search",
        "srsearch": query,
        "srlimit": 8,
        "srprop": "",
    }, api)
    return [r["title"] for r in data.get("query", {}).get("search", [])]


def fetch_wikitext(title: str, api: str = HU_WIKI_API) -> str | None:
    data = wiki_api({
        "action": "query",
        "prop": "revisions",
        "rvprop": "content",
        "rvslots": "main",
        "titles": title,
        "redirects": "1",
    }, api)
    page = data["query"]["pages"][0]
    if "revisions" not in page:
        return None
    return page["revisions"][0]["slots"]["main"]["content"]


def detect_season_number(heading: str, fallback: int | None = None) -> int | None:
    low = heading.lower()
    m = re.search(r"(\d+)\s*\.\s*évad", low)
    if m:
        return int(m.group(1))
    m = re.search(r"(?:évad|season)\s*(\d+)", low)
    if m:
        return int(m.group(1))
    for word, num in HU_ORDINALS.items():
        if re.search(rf"\b{re.escape(word)}\b", low):
            return num
    if "évad" in low or "season" in low:
        return fallback
    return None


def parse_hu_episode_list(wikitext: str) -> dict[str, str]:
    """Magyar epizódcímek kinyerése a magyar Wikipédia epizódlista wikitextjéből.

    A magyar Wikipédia epizódlistái általában évad-szakaszokra vannak osztva
    (pl. "=== 1. évad ===" vagy "=== Első évad (2013) ==="), és az
    {{Epizódok listája}} sablonban "| magyar címN = ..." paramétereket
    használnak, ahol N az adott évadon belüli epizódszám.
    """
    titles: dict[str, str] = {}
    sections: list[tuple[str, str]] = []
    current_heading: str | None = None
    current_lines: list[str] = []
    for line in wikitext.splitlines():
        m = re.match(r"^(={2,6})\s*(.*?)\s*\1\s*$", line)
        if m:
            if current_heading is not None:
                sections.append((current_heading, "\n".join(current_lines)))
            current_heading = m.group(2)
            current_lines = []
        else:
            current_lines.append(line)
    if current_heading is not None:
        sections.append((current_heading, "\n".join(current_lines)))

    season_counter = 0
    for heading, body in sections:
        low = heading.lower()
        if "évad" not in low and "season" not in low:
            continue
        season_counter += 1
        season = detect_season_number(heading, fallback=season_counter)
        if season is None:
            continue
        for m in re.finditer(
            r"\|\s*magyar[\s_]*c[íi]m\s*(\d+)\s*=\s*((?:[^|\n]|\[\[[^\]]*\]\])*)",
            body,
        ):
            ep = int(m.group(1))
            title = clean_wiki(m.group(2))
            if title:
                titles[f"{season}-{ep}"] = title
    return titles


def fetch_hu_titles(show_name: str) -> tuple[dict[str, str], str | None]:
    """Magyar epizódcímek keresése a magyar Wikipédián (ha van ilyen oldal)."""
    seen: set[str] = set()
    queries = [
        f"{show_name} epizódjainak listája",
        f"{show_name} epizódok listája",
        f"{show_name} epizódlista",
    ]
    for query in queries:
        try:
            results = wiki_search(query)
        except Exception:
            time.sleep(0.5)
            continue
        candidates = [t for t in results if "epizód" in t.lower() and t not in seen]
        for title in candidates[:2]:
            seen.add(title)
            try:
                time.sleep(0.3)
                wtext = fetch_wikitext(title)
            except Exception:
                continue
            if not wtext:
                continue
            titles = parse_hu_episode_list(wtext)
            if titles:
                return titles, title
    return {}, None


def premiered_year(show: dict) -> int | None:
    premiered = show.get("premiered") or ""
    m = re.match(r"(\d{4})", premiered)
    return int(m.group(1)) if m else None


def norm_title(text: str) -> str:
    text = text.lower()
    text = re.sub(r"[^\w\s]", " ", text, flags=re.UNICODE)
    return re.sub(r"\s+", " ", text).strip()


def find_tvmaze_show(name: str, year: int | None = None) -> dict | None:
    """TVmaze sorozat keresése név (és opcionális évszám) alapján."""
    url = TVMAZE_SEARCH_URL + urllib.parse.quote(name)
    try:
        results = get_json(url)
    except Exception as exc:
        print(f"  TVmaze keresési hiba: {exc}")
        return None
    if not results:
        print(f"  TVmaze: nincs találat erre: {name!r}")
        return None

    target = norm_title(name)
    best = None
    best_score = -1.0
    for r in results:
        show = r.get("show") or {}
        cand = show.get("name") or ""
        cand_norm = norm_title(cand)
        score = SequenceMatcher(None, target, cand_norm).ratio()
        if target == cand_norm:
            score += 1.0
        cand_year = premiered_year(show)
        if year and cand_year:
            if cand_year == year:
                score += 0.6
            elif abs(cand_year - year) <= 1:
                score += 0.2
            else:
                score -= 0.4
        if score > best_score:
            best_score = score
            best = show

    if not best:
        return None
    p_year = premiered_year(best)
    print(
        f"  TVmaze találat: {best.get('name')} (id {best.get('id')}"
        + (f", {p_year}" if p_year else "")
        + ")"
    )
    if best_score < 0.55:
        print("  FIGYELEM: bizonytalan találat. Ha nem ez a sorozat, használd a")
        print("  --tvmaze-id N vagy a --title \"...\" --year YYYY opciókat.")
        return None
    return best


def load_metadata(show_id: int, refresh: bool = False) -> dict:
    CACHE_DIR.mkdir(exist_ok=True)
    cache_file = CACHE_DIR / f"{show_id}.json"
    if cache_file.exists() and not refresh:
        try:
            cached = json.loads(cache_file.read_text(encoding="utf-8"))
            if cached.get("episodes") and cached.get("show"):
                if "cast" not in cached:
                    try:
                        cast = get_json(TVMAZE_CAST_URL.format(id=show_id)) or []
                        cached["cast"] = cast
                        cache_file.write_text(
                            json.dumps(cached, ensure_ascii=False, indent=2), encoding="utf-8"
                        )
                        print(f"  TVmaze szereplők frissítve: {len(cast)} fő")
                    except Exception as exc:
                        print(f"  FIGYELEM: TVmaze szereplők lekérése sikertelen: {exc}")
                return cached
        except Exception:
            pass

    # régi, csak Avatarhoz tartozó cache átvétele, ha még megvan
    if not refresh and show_id == 555 and LEGACY_AVATAR_CACHE.exists():
        try:
            legacy = json.loads(LEGACY_AVATAR_CACHE.read_text(encoding="utf-8"))
            if (legacy.get("show") or {}).get("id") == 555 and legacy.get("episodes"):
                legacy.setdefault("hu_titles", {})
                if "cast" not in legacy:
                    try:
                        legacy["cast"] = get_json(TVMAZE_CAST_URL.format(id=show_id)) or []
                    except Exception:
                        legacy["cast"] = []
                cache_file.write_text(
                    json.dumps(legacy, ensure_ascii=False, indent=2), encoding="utf-8"
                )
                return legacy
        except Exception:
            pass

    print(f"TVmaze + magyar Wikipédia adatok letöltése (id {show_id})...")
    show = get_json(TVMAZE_SHOW_URL.format(id=show_id))
    episodes = show.get("_embedded", {}).get("episodes", [])
    cast: list = []
    try:
        cast = get_json(TVMAZE_CAST_URL.format(id=show_id)) or []
    except Exception as exc:
        print(f"  FIGYELEM: TVmaze szereplők lekérése sikertelen: {exc}")
    hu_titles: dict[str, str] = {}
    hu_page: str | None = None
    try:
        time.sleep(0.2)
        hu_titles, hu_page = fetch_hu_titles(show.get("name") or "")
    except Exception as exc:  # a címek nélkül is működik
        print(f"  FIGYELEM: magyar címek letöltése sikertelen: {exc}")
    data = {
        "show": show,
        "episodes": episodes,
        "hu_titles": hu_titles,
        "hu_page": hu_page,
        "cast": cast,
    }
    cache_file.write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")
    print(f"  kész: {len(episodes)} epizód, {len(hu_titles)} magyar cím, {len(cast)} szereplő")
    return data


def short_english_title(name: str) -> str:
    return re.sub(r"^Book .*? - Chapter [^:]+:\s*", "", name).strip()


def episode_map(meta: dict) -> dict[tuple[int, int], dict]:
    out = {}
    for ep in meta["episodes"]:
        s, n = ep.get("season"), ep.get("number")
        if s and n:
            out[(int(s), int(n))] = ep
    return out


# --------------------------------------------------------------------------- #
# Naming helpers
# --------------------------------------------------------------------------- #

def sanitize_filename(text: str) -> str:
    text = text.replace(":", " -").replace('"', "'")
    text = re.sub(r'[<>/*?|\\]', "", text)
    text = re.sub(r"\s+", " ", text).strip()
    text = text.rstrip(" .")
    return text


def sanitize_show_title(text: str) -> str:
    text = text.replace('"', "'")
    text = re.sub(r'[<>:/*?|\\]', "", text)
    text = re.sub(r"\s+", " ", text).strip()
    return text.rstrip(" .")


def build_show_dir_name(show: dict, fallback_year: int | None = None) -> str:
    title = sanitize_show_title(show.get("name") or "Unknown Show")
    year = premiered_year(show) or fallback_year
    return f"{title} ({year})" if year else title


def multi_title(parts: list[str]) -> str:
    if not parts:
        return ""
    if len(parts) == 1:
        return parts[0]
    if len(parts) > 1:
        matches = [MULTI_PART_RE.match(p) for p in parts]
        if all(matches):
            prefixes = {m.group(1) for m in matches if m}
            numbers = [int(m.group(2)) for m in matches if m]
            if len(prefixes) == 1:
                prefix = prefixes.pop()
                if len(set(numbers)) > 1:
                    return f"{prefix}, Parts {min(numbers)}-{max(numbers)}"
                return f"{prefix}, Part {numbers[0]}"
        return " & ".join(parts)
    return ""


def parse_episode_tag(stem: str):
    m = EP_RE.search(stem)
    if not m:
        return None
    season = int(m.group(1))
    first = int(m.group(2))
    tail = m.group(3) or ""
    rest = [int(x) for x in re.findall(r"\d+", tail)]
    eps = [first] + rest
    tag = f"S{season:02d}E{first:02d}" + "".join(f"-E{e:02d}" for e in eps[1:])
    return season, eps, tag


def season_number_from_dir(name: str):
    m = SEASON_DIR_RE.search(name)
    if m:
        for g in m.groups():
            if g:
                return int(g)
    low = name.lower()
    if "évad" in low or "evad" in low:
        for word, num in HU_ORDINALS.items():
            if re.search(rf"\b{re.escape(word)}\b", low):
                return num
    return None


def plausible_year(y: int) -> bool:
    return 1900 <= y <= datetime.now().year + 2


def parse_folder_name(folder_name: str) -> tuple[str, int | None]:
    """Sorozat cím és opcionális évszám kinyerése mappanévből.

    Kezeli a tiszta "Show Name (Year)" és a scene release neveket is, pl.
    "Hannibal.COMPLETE.BDRip.x264.Hun.Eng-HOONIGAN" -> ("Hannibal", None)
    "Breaking.Bad.S01-S05.1080p.BluRay.x264-GRP" -> ("Breaking Bad", None)
    """
    s = folder_name.strip()
    year: int | None = None
    m = re.search(r"\s*[\(\[]\s*((?:19|20)\d{2})\s*[\)\]]\s*$", s)
    if m and plausible_year(int(m.group(1))):
        year = int(m.group(1))
        s = s[:m.start()].strip()
    s = re.sub(r"[._]+", " ", s)
    s = re.sub(r"\s+", " ", s).strip()
    tokens = s.split(" ")
    cut = None
    for i, tok in enumerate(tokens):
        if i == 0:
            continue
        low = tok.lower().strip("()[]")
        if re.fullmatch(r"(?:19|20)\d{2}", low) and plausible_year(int(low)):
            cut = i
            if year is None:
                year = int(low)
            break
        if SCENE_TOKEN_RE.match(low):
            cut = i
            break
    name = " ".join(tokens[:cut]) if cut is not None else s
    name = name.strip(" -")
    return name, year


def parse_movie_folder_name(folder_name: str) -> tuple[str, int | None]:
    """Film címe és évszáma a mappanévből (scene release vagy "Cím (Év)").

    Pl. "Frozen.II.2019.2160p.UHD.BluRay..." -> ("Frozen II", 2019)
    "Phineas.es.Ferb.a.2.dimenzioban.2011.1080p..." -> ("Phineas es Ferb a 2 dimenzioban", 2011)
    """
    s = folder_name.strip()
    year: int | None = None
    m = re.search(r"\s*[\(\[]\s*((?:19|20)\d{2})\s*[\)\]]\s*$", s)
    if m and plausible_year(int(m.group(1))):
        year = int(m.group(1))
        s = s[:m.start()].strip()
    s = re.sub(r"[._]+", " ", s)
    s = re.sub(r"\s+", " ", s).strip()
    tokens = s.split(" ")
    cut = None
    for i, tok in enumerate(tokens):
        if i == 0:
            continue
        low = tok.lower().strip("()[]")
        if re.fullmatch(r"(?:19|20)\d{2}", low) and plausible_year(int(low)):
            cut = i
            if year is None:
                year = int(low)
            break
        if SCENE_TOKEN_RE.match(low):
            cut = i
            break
    head = tokens[:cut] if cut is not None else tokens
    if year is None:
        # évszám a cím végén (pl. "Blade Runner 2049 2017" esetén a 2017)
        for i in range(len(head) - 1, 0, -1):
            low = head[i].strip("()[]")
            if re.fullmatch(r"(?:19|20)\d{2}", low) and plausible_year(int(low)):
                year = int(low)
                head = head[:i]
                break
    title = " ".join(head).strip(" -")
    return title, year


def parse_scene_nfo(path: Path) -> bool:
    """True, ha a fájl nem XML (pl. scene ASCII NFO)."""
    try:
        head = path.read_bytes()[:256].lstrip()
    except OSError:
        return False
    if head.startswith(b"\xef\xbb\xbf"):  # UTF-8 BOM
        head = head[3:].lstrip()
    return not head.startswith(b"<?xml") and not head.startswith(b"<")


def read_tvmaze_id_from_nfo(path: Path) -> int | None:
    if not path.is_file():
        return None
    try:
        root = ET.parse(path).getroot()
    except Exception:
        return None
    for u in root.findall("uniqueid"):
        if (u.get("type") or "").lower() == "tvmaze" and u.text and u.text.strip().isdigit():
            return int(u.text.strip())
    return None


# --------------------------------------------------------------------------- #
# Rename planning / execution
# --------------------------------------------------------------------------- #

def relative_to(path: Path, base: Path) -> str:
    try:
        return str(path.relative_to(base))
    except ValueError:
        return str(path)


def iter_season_dirs(show_dir: Path) -> list[tuple[int, Path]]:
    season_dirs = []
    for child in sorted(show_dir.iterdir()):
        if not child.is_dir():
            continue
        num = season_number_from_dir(child.name)
        if num is None:
            continue
        # csak akkor évad mappa, ha közvetlenül vannak benne videók, vagy nincs
        # benne további mappa (különben pl. egy "Show.S01-S03" gyűjtőmappa lenne)
        has_direct_video = any(
            f.is_file() and f.suffix.lower() in VIDEO_EXTS for f in child.iterdir()
        )
        has_subdirs = any(f.is_dir() for f in child.iterdir())
        if has_direct_video or not has_subdirs:
            season_dirs.append((num, child))
    return season_dirs


def episode_filename(show_name: str, meta: dict, s_num: int, ep_nums: list[int], tag: str, suffix: str) -> str:
    eps_by_key = episode_map(meta)
    titles = []
    for e in ep_nums:
        ep = eps_by_key.get((s_num, e))
        if ep:
            titles.append(short_english_title(ep.get("name") or ""))
    title = sanitize_filename(multi_title(titles)) if titles else ""
    if title:
        new_stem = f"{show_name} - {tag} - {title}"
    else:
        new_stem = f"{show_name} - {tag}"
    new_name = new_stem + suffix
    if len(new_name) > 200:
        new_name = new_name[: 200 - len(suffix)].rstrip(" .-") + suffix
    return new_name


def rename_plan(show_dir: Path, meta: dict, show_name: str) -> list[dict]:
    """Visszaadja a szükséges átnevezések listáját (még nem hajtja végre)."""
    plan: list[dict] = []

    # 1) évad mappák és bennük a videók
    # (fontos: előbb a fájlokat nevezzük át, és csak utána az évad mappát)
    for season_num, sdir in iter_season_dirs(show_dir):
        for f in sorted(sdir.iterdir()):
            if not f.is_file():
                continue
            suffix = f.suffix.lower()
            if suffix in VIDEO_EXTS:
                parsed = parse_episode_tag(f.stem)
                if not parsed:
                    print(f"  FIGYELEM: nem ismerem fel az epizódszámot: {f.name}")
                    continue
                _, ep_nums, tag = parsed
                new_name = episode_filename(show_name, meta, season_num, ep_nums, tag, f.suffix)
                if f.name != new_name:
                    plan.append({
                        "type": "episode",
                        "old": f,
                        "new": f.with_name(new_name),
                        "season": season_num,
                        "episodes": ep_nums,
                    })
            elif suffix == ".nfo" and parse_scene_nfo(f):
                plan.append({
                    "type": "scene-nfo",
                    "old": f,
                    "new": f.with_name(f.name + ".bak"),
                })

        if sdir.name != f"Season {season_num:02d}":
            plan.append({
                "type": "season-dir",
                "old": sdir,
                "new": sdir.with_name(f"Season {season_num:02d}"),
            })

    # 2) gyökérben lévő videók (évadmappa nélküli sorozatok) és scene NFO-k
    for f in sorted(show_dir.iterdir()):
        if not f.is_file():
            continue
        suffix = f.suffix.lower()
        if suffix in VIDEO_EXTS:
            parsed = parse_episode_tag(f.stem)
            if not parsed:
                continue
            s_num, ep_nums, tag = parsed
            new_name = episode_filename(show_name, meta, s_num, ep_nums, tag, f.suffix)
            if f.name != new_name:
                plan.append({
                    "type": "episode",
                    "old": f,
                    "new": f.with_name(new_name),
                    "season": s_num,
                    "episodes": ep_nums,
                })
        elif suffix == ".nfo" and parse_scene_nfo(f):
            plan.append({
                "type": "scene-nfo",
                "old": f,
                "new": f.with_name(f.name + ".bak"),
            })

    # 3) sorozat mappa átnevezése (utolsó lépés)
    if show_dir.name != show_name:
        plan.append({
            "type": "show-dir",
            "old": show_dir,
            "new": show_dir.with_name(show_name),
        })
    return plan


def append_log(entries: list[dict]) -> None:
    if not entries:
        return
    existing = []
    if LOG_FILE.exists():
        try:
            existing = json.loads(LOG_FILE.read_text(encoding="utf-8"))
        except Exception:
            existing = []
    existing.extend(entries)
    LOG_FILE.write_text(json.dumps(existing, ensure_ascii=False, indent=2), encoding="utf-8")


# --------------------------------------------------------------------------- #
# qBittorrent Web API (seedelés megőrzése átnevezéskor)
# --------------------------------------------------------------------------- #

class QbError(Exception):
    pass


class QbClient:
    """Minimal qBittorrent Web API client for file/folder renames while seeding."""

    def __init__(self, url: str, username: str, password: str) -> None:
        self.url = url.rstrip("/")
        self.username = username
        self.password = password
        self.cookies = http.cookiejar.CookieJar()
        self.opener = urllib.request.build_opener(
            urllib.request.HTTPCookieProcessor(self.cookies)
        )
        self._torrents = None
        self._files: dict[str, list[dict]] = {}

    def _request(self, method: str, path: str, params: dict | None = None):
        url = self.url + path
        headers = {
            "Referer": self.url + "/",
            "Origin": self.url,
            "Accept": "application/json",
            "User-Agent": USER_AGENT,
        }
        data = None
        if params is not None:
            encoded = urllib.parse.urlencode(params)
            if method == "GET":
                url += ("&" if "?" in url else "?") + encoded
            else:
                data = encoded.encode("utf-8")
                headers["Content-Type"] = "application/x-www-form-urlencoded"
        req = urllib.request.Request(url, data=data, method=method, headers=headers)
        try:
            with self.opener.open(req, timeout=20) as resp:
                return resp.status, resp.read().decode("utf-8", "replace")
        except urllib.error.HTTPError as exc:
            raise QbError(f"HTTP {exc.code} ({path})") from None
        except Exception as exc:
            raise QbError(str(exc)) from None

    def login(self) -> None:
        status, body = self._request(
            "POST", "/api/v2/auth/login", {"username": self.username, "password": self.password}
        )
        if status not in (200, 204) or body.strip() == "Fails.":
            raise QbError("qBittorrent bejelentkezés sikertelen (rossz jelszó?)")

    def _get_torrents(self) -> list[dict]:
        if self._torrents is None:
            _, body = self._request("GET", "/api/v2/torrents/info")
            try:
                self._torrents = json.loads(body)
            except json.JSONDecodeError as exc:
                raise QbError(f"qBittorrent torrent lista hibás: {exc}") from None
        return self._torrents

    def _get_files(self, torrent_hash: str) -> list[dict]:
        if torrent_hash not in self._files:
            _, body = self._request("GET", "/api/v2/torrents/files", {"hash": torrent_hash})
            try:
                self._files[torrent_hash] = json.loads(body)
            except json.JSONDecodeError as exc:
                raise QbError(f"qBittorrent fájllista hibás: {exc}") from None
        return self._files[torrent_hash]

    @staticmethod
    def _join(save_path: str, rel: str) -> str:
        return os.path.normpath(os.path.join(save_path, rel.replace("/", os.sep)))

    def _replace_rel_prefix(self, torrent_hash: str, old_rel: str, new_rel: str) -> None:
        old_pref = old_rel.rstrip("/") + "/"
        new_pref = new_rel.rstrip("/") + "/"
        for f in self._get_files(torrent_hash):
            name = f.get("name", "")
            if name == old_rel:
                f["name"] = new_rel
            elif name.startswith(old_pref):
                f["name"] = new_pref + name[len(old_pref):]
        for t in self._get_torrents():
            if t.get("hash") != torrent_hash:
                continue
            sp = t.get("save_path", "")
            cp = t.get("content_path", "")
            if cp and os.path.normpath(cp) == self._join(sp, old_rel):
                t["content_path"] = self._join(sp, new_rel)

    def try_rename(self, src: Path, dst: Path) -> tuple[bool, bool]:
        """Return (handled_by_qb, success). If not torrent-tracked: (False, False)."""
        p = os.path.normpath(str(src))
        is_dir = src.is_dir()
        matches: list[tuple[str, str, str]] = []
        for t in self._get_torrents():
            h = t.get("hash")
            if not h:
                continue
            sp = os.path.normpath(t.get("save_path", ""))
            if not sp or (p != sp and not p.startswith(sp + os.sep)):
                continue
            files = self._get_files(h)
            if is_dir:
                prefix = p + os.sep
                under = [f for f in files if self._join(sp, f.get("name", "")).startswith(prefix)]
                if not under:
                    continue
                rel_dir = os.path.relpath(p, sp).replace(os.sep, "/")
                rel_new = os.path.join(os.path.dirname(rel_dir), dst.name).replace(os.sep, "/")
                matches.append((h, rel_dir, rel_new))
            else:
                for f in files:
                    if self._join(sp, f.get("name", "")) == p:
                        old_rel = f.get("name", "")
                        parent = old_rel.rsplit("/", 1)[0] if "/" in old_rel else ""
                        new_rel = (parent + "/" + dst.name) if parent else dst.name
                        matches.append((h, old_rel, new_rel))
                        break
        if not matches:
            return False, False
        for h, old_rel, new_rel in matches:
            if is_dir:
                self._request("POST", "/api/v2/torrents/renameFolder", {
                    "hash": h, "oldPath": old_rel, "newPath": new_rel
                })
            else:
                self._request("POST", "/api/v2/torrents/renameFile", {
                    "hash": h, "oldPath": old_rel, "newPath": new_rel
                })
            self._replace_rel_prefix(h, old_rel, new_rel)
        for _ in range(30):
            if dst.exists():
                return True, True
            time.sleep(0.1)
        return True, False


_QB_CLIENT: QbClient | None = None
_QB_TRIED = False


def _load_qb_config() -> tuple[str, str, str] | None:
    if os.environ.get("QB_DISABLE", "").strip().lower() in ("1", "true", "yes", "on"):
        return None
    values: dict[str, str] = {}
    for k in (
        "QB_URL", "QBITTORRENT_URL", "QB_USERNAME", "QBITTORRENT_USERNAME",
        "QB_PASSWORD", "QBITTORRENT_PASSWORD",
    ):
        val = os.environ.get(k)
        if val:
            values[k] = val
    for env_path in (QB_ENV_FILE, Path("/root/.qbittorrent.env")):
        if not env_path.is_file():
            continue
        try:
            for raw in env_path.read_text(encoding="utf-8").splitlines():
                line = raw.strip()
                if not line or line.startswith("#") or "=" not in line:
                    continue
                key, val = line.split("=", 1)
                key = key.strip()
                val = val.strip().strip('"').strip("'")
                if key.startswith(("QB_", "QBITTORRENT_")) and key not in values:
                    values[key] = val
        except OSError as exc:
            print(f"FIGYELEM: {env_path} olvasási hiba: {exc}")
    url = values.get("QB_URL") or values.get("QBITTORRENT_URL")
    username = values.get("QB_USERNAME") or values.get("QBITTORRENT_USERNAME") or "admin"
    password = values.get("QB_PASSWORD") or values.get("QBITTORRENT_PASSWORD")
    if not url or not password:
        return None
    return url, username, password


def get_qb_client() -> QbClient | None:
    global _QB_CLIENT, _QB_TRIED
    if _QB_TRIED:
        return _QB_CLIENT
    _QB_TRIED = True
    cfg = _load_qb_config()
    if cfg is None:
        return None
    url, username, password = cfg
    try:
        client = QbClient(url, username, password)
        client.login()
        _QB_CLIENT = client
        print(f"qBittorrent API: csatlakozva ({url}) - az átnevezések a seedelés megőrzésével mennek.")
    except QbError as exc:
        print(
            f"FIGYELEM: qBittorrent API elérés sikertelen ({exc}); "
            "az átnevezések a fájlrendszeren történnek, a seedelés megszakadhat!"
        )
        _QB_CLIENT = None
    return _QB_CLIENT


def smart_rename(src: Path, dst: Path) -> str:
    """Rename src to dst; use qBittorrent Web API for torrent-tracked paths."""
    client = get_qb_client()
    if client is not None:
        try:
            handled, ok = client.try_rename(src, dst)
        except QbError as exc:
            print(f"  FIGYELEM: qBittorrent API hiba ({exc}), fájlrendszeres átnevezés következik.")
            handled, ok = False, False
        if handled:
            if not ok:
                raise OSError("qBittorrent API átnevezés után a cél nem jött létre")
            return "qb"
    src.rename(dst)
    return "fs"


def apply_plan(plan: list[dict], show_dir: Path) -> list[dict]:
    done: list[dict] = []
    errors = 0
    for step in plan:
        src: Path = step["old"]
        dst: Path = step["new"]
        if not src.exists():
            print(f"  KIHAGYVA (nincs meg): {relative_to(src, show_dir)}")
            continue
        if dst.exists():
            print(f"  HIBA (cél már létezik): {relative_to(dst, show_dir)}")
            errors += 1
            continue
        print(f"  {step['type']}: {relative_to(src, show_dir)}  ->  {dst.name}")
        try:
            via = smart_rename(src, dst)
        except OSError as exc:
            print(f"  HIBA: {exc}")
            errors += 1
            continue
        if via == "qb":
            print("    (qBittorrent API: a seedelés megmarad)")
        done.append({
            "action": "rename",
            "type": step["type"],
            "old": str(src),
            "new": str(dst),
            "time": datetime.now().isoformat(timespec="seconds"),
        })
        mark_changed()
    if done:
        append_log(done)
    if errors:
        print(f"  {errors} lépés sikertelen volt.")
    return done


def undo() -> int:
    log_file = LOG_FILE
    if not log_file.exists() and LEGACY_AVATAR_LOG.exists():
        log_file = LEGACY_AVATAR_LOG
        print(f"(régi Avatar log használata: {log_file.name})")
    if not log_file.exists():
        print("Nincs visszavonási log:", LOG_FILE)
        return 1
    entries = json.loads(log_file.read_text(encoding="utf-8"))
    ok = 0
    fail = 0
    for entry in reversed(entries):
        action = entry.get("action")
        if action == "create":
            p = Path(entry["path"])
            if p.exists():
                try:
                    p.unlink()
                    print(f"  törölve (generált fájl): {p.name}")
                except OSError as exc:
                    print(f"  HIBA törléskor: {exc}")
                    fail += 1
            continue
        if action != "rename":
            continue
        old = Path(entry["new"])
        new = Path(entry["old"])
        if not old.exists():
            print(f"  KIHAGYVA (nincs meg): {old}")
            continue
        if new.exists():
            print(f"  HIBA (cél már létezik): {new}")
            fail += 1
            continue
        print(f"  vissza: {old.name}  ->  {new.name}")
        try:
            smart_rename(old, new)
            ok += 1
        except OSError as exc:
            print(f"  HIBA: {exc}")
            fail += 1
    if ok and fail == 0 and log_file.name == LOG_FILE.name:
        log_file.unlink()
    print(f"Visszavonva: {ok} átnevezés, hiba: {fail}")
    return 0 if fail == 0 else 1


# --------------------------------------------------------------------------- #
# NFO / image generation
# --------------------------------------------------------------------------- #

def indent_xml(elem: ET.Element, space: str = "  ", level: int = 0) -> None:
    """Sağlam, Python 3.7/3.8-kompatibilis XML formázás (helyettesíti az
    ET.indent-et, ami csak Python 3.9+ alatt van). Ugyanazt az eredményt adja."""
    children = list(elem)
    if not children:
        return
    if elem.text is None or not elem.text.strip():
        elem.text = "\n" + space * (level + 1)
    for i, child in enumerate(children):
        indent_xml(child, space, level + 1)
        if i < len(children) - 1:
            child.tail = "\n" + space * (level + 1)
        else:
            child.tail = "\n" + space * level


def xml_text(root: ET.Element) -> str:
    indent_xml(root, space="  ")
    body = ET.tostring(root, encoding="unicode")
    return '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n' + body + "\n"


def write_xml_logged(
    path: Path, root: ET.Element, apply: bool, keep_existing: bool = False
) -> tuple[bool, bool]:
    """(megírva/változott?, új fájl volt-e?). Csak akkor ír, ha szükséges."""
    if keep_existing and path.exists():
        return False, False
    text = xml_text(root)
    existed = path.exists()
    if existed:
        try:
            if path.read_text(encoding="utf-8", errors="replace") == text:
                return False, False
        except OSError:
            pass
    if apply:
        path.write_text(text, encoding="utf-8")
    return True, not existed


def add_text(parent: ET.Element, tag: str, value) -> ET.Element | None:
    if value is None:
        return None
    text = str(value).strip()
    if not text:
        return None
    el = ET.SubElement(parent, tag)
    el.text = text
    return el


def build_tvshow_nfo(show: dict, cast: list | None = None) -> ET.Element:
    root = ET.Element("tvshow")
    title = show.get("name") or "Unknown Show"
    add_text(root, "title", title)
    add_text(root, "originaltitle", title)
    add_text(root, "showtitle", title)
    add_text(root, "sorttitle", title)
    year = premiered_year(show)
    if year:
        add_text(root, "year", year)
    add_text(root, "premiered", show.get("premiered"))
    add_text(root, "status", show.get("status"))
    add_text(root, "plot", clean_html(show.get("summary")))
    add_text(root, "runtime", show.get("runtime") or show.get("averageRuntime"))
    for genre in show.get("genres") or []:
        add_text(root, "genre", genre)
    network = (show.get("network") or {}).get("name")
    add_text(root, "studio", network)
    rating = (show.get("rating") or {}).get("average")
    add_text(root, "rating", rating)
    ext = show.get("externals") or {}
    if ext.get("thetvdb"):
        u = ET.SubElement(root, "uniqueid", {"type": "tvdb", "default": "true"})
        u.text = str(ext["thetvdb"])
    if ext.get("imdb"):
        u = ET.SubElement(root, "uniqueid", {"type": "imdb"})
        u.text = str(ext["imdb"])
    if show.get("id"):
        u = ET.SubElement(root, "uniqueid", {"type": "tvmaze"})
        u.text = str(show["id"])
    merged_cast: dict[str, list[str]] = {}
    for member in cast or []:
        if not isinstance(member, dict):
            continue
        person = (member.get("person") or {}).get("name")
        if not person:
            continue
        roles = merged_cast.setdefault(person, [])
        role = (member.get("character") or {}).get("name") or ""
        if role and role not in roles:
            roles.append(role)
    for person, roles in list(merged_cast.items())[:20]:
        actor = ET.SubElement(root, "actor")
        add_text(actor, "name", person)
        if roles:
            add_text(actor, "role", " / ".join(roles))
    img = (show.get("image") or {}).get("original") or (show.get("image") or {}).get("medium")
    if img:
        thumb = ET.SubElement(root, "thumb", {"aspect": "poster"})
        thumb.text = img
    return root


def build_episode_nfo(ep: dict, s_num: int, e_num: int, hu_title: str | None) -> ET.Element:
    root = ET.Element("episodedetails")
    en_title = short_english_title(ep.get("name") or "")
    add_text(root, "title", hu_title or en_title)
    add_text(root, "originaltitle", en_title)
    add_text(root, "season", s_num)
    add_text(root, "episode", e_num)
    add_text(root, "aired", ep.get("airdate"))
    add_text(root, "plot", clean_html(ep.get("summary")))
    add_text(root, "runtime", ep.get("runtime"))
    rating = (ep.get("rating") or {}).get("average")
    add_text(root, "rating", rating)
    if ep.get("id"):
        u = ET.SubElement(root, "uniqueid", {"type": "tvmaze"})
        u.text = str(ep["id"])
    img = (ep.get("image") or {}).get("medium") or (ep.get("image") or {}).get("original")
    if img:
        thumb = ET.SubElement(root, "thumb")
        thumb.text = img
    return root


def needs_download(dest: Path) -> bool:
    return not (dest.exists() and dest.stat().st_size > 0)


def download_file(url: str, dest: Path) -> bool:
    try:
        if not needs_download(dest):
            return False
        data = http_get(url, timeout=60)
        if len(data) < 1000:
            return False
        dest.write_bytes(data)
        return True
    except Exception as exc:
        print(f"  kép letöltés hiba ({dest.name}): {exc}")
        return False


def iter_episode_videos(show_dir: Path):
    """(évadszám, fájl, epizódszámok) a gyökérben és az évad mappákban lévő videókhoz."""
    for f in sorted(show_dir.iterdir()):
        if f.is_file() and f.suffix.lower() in VIDEO_EXTS:
            parsed = parse_episode_tag(f.stem)
            if parsed:
                yield parsed[0], f, parsed[1]
    for s_num, sdir in iter_season_dirs(show_dir):
        for f in sorted(sdir.iterdir()):
            if not f.is_file() or f.suffix.lower() not in VIDEO_EXTS:
                continue
            parsed = parse_episode_tag(f.stem)
            if not parsed:
                print(f"  FIGYELEM: nem ismerem fel az epizódszámot: {f.name}")
                continue
            yield s_num, f, parsed[1]


def write_metadata(
    show_dir: Path, meta: dict, with_nfo: bool, with_images: bool, apply: bool,
    keep_existing: bool = False,
) -> None:
    show = meta["show"]
    eps_by_key = episode_map(meta)
    hu_titles = meta.get("hu_titles", {})
    written_nfo = 0
    skipped_multi = 0
    downloaded = 0
    created_paths: list[Path] = []

    # tvshow.nfo
    if with_nfo:
        tvshow_nfo = show_dir / "tvshow.nfo"
        changed, is_new = write_xml_logged(
            tvshow_nfo, build_tvshow_nfo(show, meta.get("cast")), apply,
            keep_existing=keep_existing,
        )
        if changed:
            written_nfo += 1
        if apply and is_new:
            created_paths.append(tvshow_nfo)

    # poster
    if with_images:
        img = (show.get("image") or {}).get("original") or (show.get("image") or {}).get("medium")
        if img:
            for name in ("poster.jpg", "folder.jpg"):
                dest = show_dir / name
                if apply:
                    if download_file(img, dest):
                        downloaded += 1
                        created_paths.append(dest)
                elif needs_download(dest):
                    downloaded += 1

    for s_num, f, ep_nums in iter_episode_videos(show_dir):
        if len(ep_nums) > 1:
            skipped_multi += 1
            continue
        e_num = ep_nums[0]
        ep = eps_by_key.get((s_num, e_num))
        if not ep:
            print(f"  FIGYELEM: nincs TVmaze adat: S{s_num:02d}E{e_num:02d}")
            continue
        if with_nfo:
            nfo_path = f.with_suffix(".nfo")
            root = build_episode_nfo(ep, s_num, e_num, hu_titles.get(f"{s_num}-{e_num}"))
            changed, is_new = write_xml_logged(
                nfo_path, root, apply, keep_existing=keep_existing
            )
            if changed:
                written_nfo += 1
            if apply and is_new:
                created_paths.append(nfo_path)
        if with_images:
            img = (ep.get("image") or {}).get("medium") or (ep.get("image") or {}).get("original")
            if img:
                dest = f.with_name(f.stem + "-thumb.jpg")
                if apply:
                    if download_file(img, dest):
                        downloaded += 1
                        created_paths.append(dest)
                elif needs_download(dest):
                    downloaded += 1

    if apply and created_paths:
        now = datetime.now().isoformat(timespec="seconds")
        append_log([
            {"action": "create", "type": "metadata", "path": str(p), "time": now}
            for p in created_paths
        ])
    if apply and (written_nfo > 0 or downloaded > 0 or created_paths):
        mark_changed()
    if with_nfo:
        print(f"NFO fájlok: {written_nfo} db (ebből {skipped_multi} többepizódos fájlhoz nem készül helyi NFO)")
    if with_images:
        print(f"Képek: {downloaded} db")


# --------------------------------------------------------------------------- #
# Movies (IMDb suggestion + magyar Wikipédia)
# --------------------------------------------------------------------------- #

def imdb_suggest(query: str) -> list[dict]:
    url = IMDB_SUGGEST_URL.format(query=urllib.parse.quote(query))
    data = get_json(url, headers=IMDB_HEADERS)
    return data.get("d") or []


def find_imdb_by_id(imdb_id: str) -> dict | None:
    try:
        for x in imdb_suggest(imdb_id):
            if x.get("id") == imdb_id:
                return x
    except Exception as exc:
        print(f"  IMDb lekérdezési hiba: {exc}")
    return None


def find_imdb_movie(title: str, year: int | None = None) -> dict | None:
    """Film azonosítása az IMDb suggestion API-val cím (és év) alapján."""
    queries = []
    if year:
        queries.append(f"{title} {year}")
    queries.append(title)
    seen_q: set[str] = set()
    for q in queries:
        if not q or q in seen_q:
            continue
        seen_q.add(q)
        try:
            results = imdb_suggest(q)
        except Exception as exc:
            print(f"  IMDb keresési hiba: {exc}")
            continue
        best = None
        best_score = -1.0
        for idx, x in enumerate(results[:15]):
            if not str(x.get("id", "")).startswith("tt") or not x.get("l"):
                continue
            cy = x.get("y")
            if year and cy:
                try:
                    if abs(int(cy) - int(year)) > 1:
                        continue
                except (TypeError, ValueError):
                    cy = None
            sim = SequenceMatcher(None, norm_title(title), norm_title(x["l"])).ratio()
            score = sim + max(0.0, 0.35 - 0.05 * idx)
            if year and cy:
                try:
                    if int(cy) == int(year):
                        score += 0.7
                    elif abs(int(cy) - int(year)) <= 1:
                        score += 0.25
                except (TypeError, ValueError):
                    pass
            qtype = (x.get("q") or "").lower()
            if qtype in ("feature", "tv movie", "tv-film", "tvmovie"):
                score += 0.2
            elif qtype == "video":
                score += 0.05
            elif qtype == "short":
                score -= 0.15
            elif "series" in qtype:
                score -= 0.3
            if score > best_score:
                best_score = score
                best = x
        if best:
            print(
                f"  IMDb találat: {best.get('l')} ({best.get('y')}) "
                f"[{best.get('q')}] {best.get('id')}"
            )
            if (best.get("q") or "").lower() == "short":
                print("  (Az IMDb rövidfilmként tartja nyilván; rövid dokumentumfilmeknél ez normális.)")
            return best
    print(f"  IMDb: nincs megfelelő találat erre: {title!r}" + (f" ({year})" if year else ""))
    return None


def _split_template_args(inner: str) -> list[str]:
    """Sablon belső tartalmának felbontása | mentén, a [[link|...]] és
    {{sablon|...}} pipe-okat nem bontva szét."""
    parts: list[str] = []
    buf: list[str] = []
    depth_t = 0
    depth_l = 0
    i = 0
    while i < len(inner):
        two = inner[i:i + 2]
        if two == "{{":
            depth_t += 1
            buf.append(two)
            i += 2
            continue
        if two == "}}":
            depth_t = max(0, depth_t - 1)
            buf.append(two)
            i += 2
            continue
        if two == "[[":
            depth_l += 1
            buf.append(two)
            i += 2
            continue
        if two == "]]":
            depth_l = max(0, depth_l - 1)
            buf.append(two)
            i += 2
            continue
        ch = inner[i]
        if ch == "|" and depth_t == 0 and depth_l == 0:
            parts.append("".join(buf))
            buf = []
            i += 1
            continue
        buf.append(ch)
        i += 1
    parts.append("".join(buf))
    return parts


def _strip_templates_rich(text: str) -> str:
    pat = re.compile(r"\{\{([^{}]*)\}\}")
    keep_names = {"plainlist", "ubl", "unbulleted list", "hlist", "flatlist", "cslist"}
    prev = None
    while prev != text:
        prev = text

        def repl(m):
            parts = _split_template_args(m.group(1))
            name = parts[0].strip().lower()
            if name in keep_names:
                return "\n".join(p for p in parts[1:] if p.strip())
            return ""

        text = pat.sub(repl, text)
    return text


def wiki_rich_text(text: str) -> str:
    if not text:
        return ""
    text = re.sub(r"<ref[^>]*/>", "", text)
    text = re.sub(r"<ref.*?</ref>", "", text, flags=re.S)
    text = re.sub(r"<br\s*/?>", "\n", text, flags=re.I)
    text = _strip_templates_rich(text)
    text = re.sub(r"\[\[[^\]|]*\|([^\]]*)\]\]", r"\1", text)
    text = re.sub(r"\[\[([^\]]*)\]\]", r"\1", text)
    text = re.sub(r"<[^>]+>", "", text)
    text = html.unescape(text)
    text = text.replace("'''", "").replace("''", "")
    lines = []
    for line in text.splitlines():
        line = re.sub(r"[ \t]+", " ", line).strip()
        if line:
            lines.append(line)
    return "\n".join(lines)


def wiki_list(value: str) -> list[str]:
    text = wiki_rich_text(value)
    items = []
    for line in text.splitlines():
        line = line.lstrip("*•# ").strip(" ,;")
        if line:
            items.append(line)
    return items


def find_template(text: str, name: str) -> tuple[str | None, tuple[int, int] | None]:
    m = re.search(r"\{\{\s*" + re.escape(name) + r"\b", text, re.I)
    if not m:
        return None, None
    i = m.start()
    depth = 0
    j = i
    while j < len(text) - 1:
        if text[j:j + 2] == "{{":
            depth += 1
            j += 2
            continue
        if text[j:j + 2] == "}}":
            depth -= 1
            j += 2
            if depth == 0:
                return text[i:j], (i, j)
            continue
        j += 1
    return None, None


def template_params(template_text: str) -> dict[str, str]:
    inner = template_text[2:-2]
    parts: list[str] = []
    buf: list[str] = []
    depth_t = 0
    depth_l = 0
    i = 0
    while i < len(inner):
        two = inner[i:i + 2]
        if two == "{{":
            depth_t += 1
            buf.append(two)
            i += 2
            continue
        if two == "}}":
            depth_t = max(0, depth_t - 1)
            buf.append(two)
            i += 2
            continue
        if two == "[[":
            depth_l += 1
            buf.append(two)
            i += 2
            continue
        if two == "]]":
            depth_l = max(0, depth_l - 1)
            buf.append(two)
            i += 2
            continue
        ch = inner[i]
        if ch == "|" and depth_t == 0 and depth_l == 0:
            parts.append("".join(buf))
            buf = []
            i += 1
            continue
        buf.append(ch)
        i += 1
    parts.append("".join(buf))
    params: dict[str, str] = {}
    for part in parts[1:]:
        if "=" not in part:
            continue
        k, v = part.split("=", 1)
        params[k.strip().lower()] = v.strip()
    return params


def find_heading_section(wikitext: str, names: tuple[str, ...]) -> str | None:
    lines = wikitext.splitlines()
    collecting = False
    level = 0
    buf: list[str] = []
    for line in lines:
        m = re.match(r"^(={2,6})\s*(.*?)\s*\1\s*$", line)
        if m:
            if collecting:
                if len(m.group(1)) <= level:
                    break
                buf.append(line)
                continue
            heading = m.group(2).strip().lower()
            if any(heading == n or heading.startswith(n + " ") for n in names):
                collecting = True
                level = len(m.group(1))
            continue
        if collecting:
            buf.append(line)
    if not buf:
        return None
    return "\n".join(buf)


def first_wiki_paragraph(text: str, max_len: int = 1500) -> str:
    paragraphs: list[str] = []
    cur: list[str] = []
    for line in text.splitlines():
        s = line.strip()
        if not s:
            if cur:
                paragraphs.append(" ".join(cur))
                cur = []
            continue
        if (
            s.startswith(("{{", "|", "{|", "!", "[[Fájl:", "[[Kép:", "[[File:", "[[Image:", "*", "#"))
            or re.match(r"^==+", s)
        ):
            if cur:
                paragraphs.append(" ".join(cur))
                cur = []
            continue
        cur.append(s)
    if cur:
        paragraphs.append(" ".join(cur))
    for p in paragraphs:
        cleaned = wiki_rich_text(p).replace("\n", " ").strip()
        cleaned = re.sub(r"\s+", " ", cleaned)
        if len(cleaned) >= 40:
            return cleaned[:max_len]
    return ""


def parse_hu_date(value: str) -> str | None:
    text = wiki_rich_text(value)
    m = re.search(r"(\d{4})\.?\s*([a-záéíóöőúüű]+)\s*(\d{1,2})\.?", text, re.I)
    if m:
        month = HU_MONTHS.get(m.group(2).lower())
        if month:
            return f"{int(m.group(1)):04d}-{month:02d}-{int(m.group(3)):02d}"
    return None


def parse_hu_movie_page(page_title: str, wikitext: str) -> dict:
    info: dict = {}
    tmpl, span = find_template(wikitext, "Film infobox")
    params = template_params(tmpl) if tmpl else {}

    hu_title = ""
    if params.get("cím"):
        items = wiki_list(params["cím"])
        if items:
            hu_title = items[0]
    if not hu_title:
        hu_title = re.sub(r"\s*\([^)]*\)\s*$", "", page_title).strip()
    if hu_title:
        info["title_hu"] = hu_title

    directors = wiki_list(params.get("rendező") or params.get("rendezők") or "")
    if directors:
        info["directors"] = directors

    genre_raw = params.get("műfaj") or params.get("műfajok") or ""
    genres: list[str] = []
    for g in wiki_list(genre_raw):
        for part in re.split(r",\s*", g):
            part = part.strip()
            if part:
                genres.append(part)
    if genres:
        info["genres"] = genres

    runtime_raw = params.get("időtartam") or params.get("játékidő") or params.get("hossz") or ""
    m = re.search(r"(\d+)\s*(?:perc|min)", wiki_rich_text(runtime_raw), re.I)
    if m:
        info["runtime"] = int(m.group(1))

    date_raw = (
        params.get("bemutató") or params.get("eredeti bemutató")
        or params.get("első vetítés") or params.get("megjelenés") or ""
    )
    premiered = parse_hu_date(date_raw)
    if premiered:
        info["premiered"] = premiered

    plot = ""
    plot_section = find_heading_section(wikitext, ("cselekmény", "történet", "sztori"))
    if plot_section:
        plot = first_wiki_paragraph(plot_section, max_len=1500)
    if not plot and span:
        plot = first_wiki_paragraph(wikitext[span[1]:], max_len=1200)
    if plot:
        info["plot_hu"] = plot

    cast_raw = params.get("főszereplő") or params.get("szereplők") or params.get("főszereplők") or ""
    cast: list[str] = []
    for s in wiki_list(cast_raw):
        name = re.split(r"\s+mint\s+", s)[0].strip(" ,;")
        name = re.sub(r"\s*\([^)]*\)\s*$", "", name).strip()
        name = re.sub(r"\s+", " ", name)
        if name and name not in cast and len(name) < 80:
            cast.append(name)
    if cast:
        info["stars"] = cast[:30]

    info["wiki_page"] = page_title
    return info


EN_GENRE_HINTS = [
    ("documentary", "Documentary"), ("animated", "Animation"), ("animation", "Animation"),
    ("horror", "Horror"), ("comedy", "Comedy"), ("drama", "Drama"),
    ("science fiction", "Sci-Fi"), ("sci-fi", "Sci-Fi"),
    ("action", "Action"), ("thriller", "Thriller"), ("romance", "Romance"),
    ("romantic", "Romance"), ("crime", "Crime"), ("fantasy", "Fantasy"),
    ("adventure", "Adventure"), ("mystery", "Mystery"),
    ("biographical", "Biography"), ("biopic", "Biography"), ("war", "War"),
    ("western", "Western"), ("musical", "Music"), ("sports", "Sport"), ("sport", "Sport"),
]


def parse_wiki_bullet_list(text: str) -> list[str]:
    names: list[str] = []
    for line in text.splitlines():
        s = line.strip()
        if not s.startswith("*") or s.startswith("**"):
            continue
        item = s[1:].strip()
        if not item:
            continue
        cleaned = wiki_rich_text(item).replace("\n", " ").strip()
        cleaned = re.split(
            r"\s+(?:as|mint|portrays?|plays?|voices?)\s+", cleaned, flags=re.I
        )[0]
        cleaned = re.sub(r"\s*\([^)]*\)\s*$", "", cleaned).strip(" ,;")
        cleaned = re.sub(r"\s+", " ", cleaned)
        if cleaned and len(cleaned) <= 60 and cleaned not in names:
            names.append(cleaned)
    return names


def parse_en_movie_page(page_title: str, wikitext: str) -> dict:
    """Angol Wikipédia film-infobox + Plot/Cast szakasz feldolgozása."""
    info: dict = {}
    tmpl, span = find_template(wikitext, "Infobox film")
    if not tmpl:
        tmpl, span = find_template(wikitext, "Infobox television film")
    params = template_params(tmpl) if tmpl else {}

    directors = wiki_list(params.get("director") or params.get("directors") or "")
    if directors:
        info["directors"] = directors

    rt_text = wiki_rich_text(params.get("runtime") or "")
    m = re.search(r"(\d+)\s*(?:minutes?|mins?)", rt_text, re.I)
    if m:
        info["runtime"] = int(m.group(1))
    else:
        mh = re.search(r"(\d+)\s*hours?", rt_text, re.I)
        mm = re.search(r"(\d+)\s*minutes?", rt_text, re.I)
        if mh:
            info["runtime"] = int(mh.group(1)) * 60 + (int(mm.group(1)) if mm else 0)

    rel_raw = params.get("released") or params.get("release_date") or ""
    m = re.search(r"film date\s*\|\s*(\d{4})\s*\|\s*(\d{1,2})\s*\|\s*(\d{1,2})", rel_raw)
    if m:
        info["premiered"] = f"{int(m.group(1)):04d}-{int(m.group(2)):02d}-{int(m.group(3)):02d}"
    else:
        rtxt = wiki_rich_text(rel_raw)
        m2 = re.search(r"(\d{4})-(\d{2})-(\d{2})", rtxt)
        if m2:
            info["premiered"] = f"{int(m2.group(1)):04d}-{int(m2.group(2)):02d}-{int(m2.group(3)):02d}"
        else:
            m3 = re.search(r"([A-Z][a-z]+)\s+(\d{1,2}),\s*(\d{4})", rtxt)
            if m3 and m3.group(1).lower() in EN_MONTHS:
                mon = EN_MONTHS[m3.group(1).lower()]
                info["premiered"] = f"{int(m3.group(3)):04d}-{mon:02d}-{int(m3.group(2)):02d}"

    low = wikitext.lower()
    lead_text = wikitext[span[1]:span[1] + 3000].lower() if span else wikitext[:3000].lower()
    cats = " ".join(re.findall(r"\[\[category:([^\]|]+)", low))
    hay = cats + " " + lead_text
    genres: list[str] = []
    for key, label in EN_GENRE_HINTS:
        if re.search(rf"\b{re.escape(key)}\b", hay) and label not in genres:
            genres.append(label)
    if genres:
        info["genres"] = genres[:6]

    plot = ""
    plot_section = find_heading_section(wikitext, ("plot", "synopsis", "premise", "story"))
    if plot_section:
        plot = first_wiki_paragraph(plot_section, max_len=2000)
    if not plot and span:
        plot = first_wiki_paragraph(wikitext[span[1]:], max_len=1500)
    if plot:
        info["plot_en"] = plot

    cast: list[str] = []
    cast_section = find_heading_section(wikitext, ("cast",))
    if cast_section:
        cast.extend(parse_wiki_bullet_list(cast_section))
    for s in wiki_list(params.get("starring") or ""):
        name = re.split(r"\s+as\s+", s)[0].strip(" ,;")
        if name and name not in cast:
            cast.append(name)
    if cast:
        info["stars"] = cast[:30]

    info["wiki_page_en"] = page_title
    return info


def wiki_page_matches_movie(
    wikitext: str, page_title: str, original_title: str, year,
    imdb_id: str | None, relaxed: bool = False,
) -> bool:
    low = wikitext.lower()
    if imdb_id and imdb_id.lower() in low:
        return True
    if "film infobox" not in low and "film adatlap" not in low:
        return False
    low_title = page_title.lower()
    if any(w in low_title for w in ("listája", "lista", "epizód", "egyértelműsítő", "díj")):
        return False
    tmpl, span = find_template(wikitext, "Film infobox")
    params = template_params(tmpl) if tmpl else {}
    orig = params.get("eredeti cím") or params.get("eredeti címek") or ""
    target_norm = norm_title(original_title or "")
    if orig and target_norm:
        pieces = {norm_title(x) for x in re.split(r"[/;,]", wiki_rich_text(orig))}
        if target_norm in pieces:
            return True
    lead_text = wikitext[span[1]:span[1] + 6000] if span else wikitext[:6000]
    lead_norm = norm_title(wiki_rich_text(lead_text)[:5000])
    year_ok = not year or str(year) in wikitext[:12000]
    if target_norm and target_norm in lead_norm and year_ok:
        return True
    if relaxed and year_ok:
        # utolsó esély: film infoboxos oldal a keresési találatok között
        return True
    return False


def fetch_movie_info(original_title: str, year, imdb_id: str | None) -> dict | None:
    """Magyar és/vagy angol Wikipédia adatok a filmhez (ha van róla oldal)."""
    last_exc: Exception | None = None
    fetched: dict[tuple[str, str], str | None] = {}

    def get_text(title: str, api: str) -> str | None:
        nonlocal last_exc
        key = (api, title)
        if key in fetched:
            return fetched[key]
        try:
            wtext = fetch_wikitext(title, api)
        except Exception as exc:
            last_exc = exc
            return None
        fetched[key] = wtext
        return wtext

    def check_page(title: str, trusted: bool = False, relaxed: bool = False) -> dict | None:
        wtext = get_text(title, HU_WIKI_API)
        if not wtext:
            return None
        if not trusted and not wiki_page_matches_movie(
            wtext, title, original_title, year, imdb_id, relaxed=relaxed
        ):
            return None
        return parse_hu_movie_page(title, wtext) or None

    # 1) Wikidata: IMDb ID -> magyar/angol wikicím
    links: dict[str, str] = {}
    if imdb_id and time.time() >= _WIKI_BLOCK_UNTIL:
        try:
            links = wikidata_sitelinks(imdb_id)
        except Exception as exc:
            last_exc = exc
            links = {}

    hu_info: dict | None = None
    if links.get("hu"):
        hu_info = check_page(links["hu"], trusted=True)

    # 2) ha így nincs magyar oldal, keresés a magyar Wikipédián
    if hu_info is None and time.time() >= _WIKI_BLOCK_UNTIL:
        queries: list[str] = []
        if original_title:
            if year:
                queries.append(f'"{original_title}" {year} film')
            queries.append(f"{original_title} film")
        relaxed_candidates: list[str] = []
        for q in queries:
            if time.time() < _WIKI_BLOCK_UNTIL:
                break
            try:
                results = wiki_search(q)
            except Exception as exc:
                last_exc = exc
                break
            for title in results[:3]:
                info = check_page(title)
                if info:
                    hu_info = info
                    break
                if title not in relaxed_candidates:
                    relaxed_candidates.append(title)
            if hu_info:
                break
        if hu_info is None and time.time() >= _WIKI_BLOCK_UNTIL:
            for title in relaxed_candidates[:4]:
                info = check_page(title, relaxed=True)
                if info:
                    hu_info = info
                    break

    # 3) angol Wikipédia: leírás/műfaj/rendező/hossz/premier és a teljes szereplőgárda
    en_info: dict | None = None
    en_title = links.get("en")
    en_done = False
    if en_title:
        if time.time() >= _WIKI_BLOCK_UNTIL:
            try:
                wtext = fetch_wikitext(en_title, EN_WIKI_API)
                if wtext:
                    en_info = parse_en_movie_page(en_title, wtext)
                en_done = True
            except Exception as exc:
                last_exc = exc
    elif links:
        en_done = True

    result = dict(hu_info or {})
    if en_title:
        result["wiki_page_en"] = en_title
    if en_info:
        for k in ("directors", "genres", "runtime", "premiered"):
            if en_info.get(k) and not result.get(k):
                result[k] = en_info[k]
        if en_info.get("plot_en") and not (result.get("plot_hu") or result.get("plot_en")):
            result["plot_en"] = en_info["plot_en"]
        stars = en_info.get("stars") or []
        if stars:
            result["stars"] = stars
    if result:
        result["_en_done"] = en_done
        return result
    if last_exc is not None:
        raise last_exc
    return None


def fetch_en_movie_extra(
    original_title: str, year, imdb_id: str | None, known_en_title: str | None = None
) -> tuple[dict | None, bool]:
    """Angol Wikipédia adatok pótlása régebbi cache-ekhez (cast, rendező, műfaj stb.)."""
    en_title = known_en_title
    if not en_title:
        links = wikidata_sitelinks(imdb_id)
        en_title = links.get("en")
    if not en_title:
        return None, True
    wtext = fetch_wikitext(en_title, EN_WIKI_API)
    if not wtext:
        return None, True
    return parse_en_movie_page(en_title, wtext), True


def load_movie_metadata(entry: dict, refresh: bool = False) -> dict:
    CACHE_DIR.mkdir(exist_ok=True)
    imdb_id = entry.get("id") or entry.get("imdb") or ""
    cache_file = CACHE_DIR / f"movie_{imdb_id}.json"
    data = None
    if cache_file.exists() and not refresh:
        try:
            data = json.loads(cache_file.read_text(encoding="utf-8"))
        except Exception:
            data = None
    if data is None:
        image = entry.get("i")
        if isinstance(image, dict):
            image = image.get("imageUrl")
        stars = [s.strip() for s in (entry.get("s") or "").split(",") if s.strip()]
        data = {
            "imdb": imdb_id,
            "title_original": entry.get("l") or entry.get("title_original") or "",
            "year": entry.get("y") or entry.get("year"),
            "type": entry.get("q") or entry.get("type"),
            "poster_url": image or entry.get("poster_url"),
            "stars": stars or entry.get("stars") or [],
            "title_hu": entry.get("title_hu"),
            "plot_hu": entry.get("plot_hu"),
            "plot_en": entry.get("plot_en"),
            "genres": entry.get("genres") or [],
            "directors": entry.get("directors") or [],
            "runtime": entry.get("runtime"),
            "premiered": entry.get("premiered"),
            "wiki_page": entry.get("wiki_page"),
            "wiki_page_en": entry.get("wiki_page_en"),
            "wiki_checked": False,
            "cast_enriched": False,
            "cast_version": 0,
        }
    did_fetch = False
    if (not data.get("title_hu") and not data.get("wiki_checked")) or refresh:
        did_fetch = True
        print(f"  Wikipédia adatok keresése: {data.get('title_original')} ({data.get('year')})...")
        try:
            enrich = fetch_movie_info(data.get("title_original") or "", data.get("year"), imdb_id)
            en_done = False
            if enrich:
                en_done = bool(enrich.get("_en_done"))
                for k, v in enrich.items():
                    if k.startswith("_"):
                        continue
                    if v:
                        data[k] = v
                if data.get("title_hu"):
                    print(
                        f"  Magyar cím: {data.get('title_hu')}"
                        + (f" ({data.get('wiki_page')})" if data.get("wiki_page") else "")
                    )
                elif data.get("wiki_page_en"):
                    print(f"  Angol Wikipédia adat: {data.get('wiki_page_en')} (magyar cím nincs)")
                if data.get("genres"):
                    print(f"  Műfaj: {', '.join(data['genres'][:4])}")
            else:
                print("  Wikipédia oldal nem található, az eredeti cím marad.")
                en_done = True
            data["wiki_checked"] = True
            if en_done:
                data["cast_enriched"] = True
                data["cast_version"] = CAST_VERSION
        except Exception as exc:
            print(f"  FIGYELEM: Wikipédia adat lekérése sikertelen: {exc}")

    # régebbi cache-ek automatikus kiegészítése: teljes cast + hiányzó angol adatok
    if (not data.get("cast_enriched") or data.get("cast_version") != CAST_VERSION) and not did_fetch:
        try:
            en_info, en_done = fetch_en_movie_extra(
                data.get("title_original") or "", data.get("year"), imdb_id,
                data.get("wiki_page_en"),
            )
            if en_info:
                if en_info.get("directors"):
                    data["directors"] = en_info["directors"]
                for k in ("genres", "runtime", "premiered"):
                    if en_info.get(k) and not data.get(k):
                        data[k] = en_info[k]
                if en_info.get("plot_en") and not (data.get("plot_hu") or data.get("plot_en")):
                    data["plot_en"] = en_info["plot_en"]
                stars = en_info.get("stars") or []
                if stars and stars != (data.get("stars") or []):
                    data["stars"] = stars
                    print(f"  Szereplők frissítve: {len(stars)} fő")
                if en_info.get("wiki_page_en"):
                    data["wiki_page_en"] = en_info["wiki_page_en"]
                if not data.get("genres"):
                    data["genres"] = []
            if en_done:
                data["cast_enriched"] = True
                data["cast_version"] = CAST_VERSION
        except Exception as exc:
            print(f"  FIGYELEM: angol Wikipédia szereplők lekérése sikertelen: {exc}")
    cache_file.write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")
    return data


def movie_title_hu(movie: dict) -> str:
    return movie.get("title_hu") or movie.get("title_original") or movie.get("title") or "Unknown Movie"


def poster_download_url(url: str | None, width: int = 800) -> str | None:
    """IMDb kép URL átméretezése kisebb (letölthető) változatra."""
    if not url:
        return url
    if "media-amazon.com" in url and "._V1_" in url:
        resized = re.sub(
            r"\._V1_[^/]*?\.(jpg|jpeg|png)$",
            rf"._V1_QL75_UX{width}_.\1",
            url,
            flags=re.I,
        )
        if resized != url:
            return resized
    return url


def build_movie_dir_name(movie: dict, fallback_year: int | None = None) -> str:
    title = sanitize_show_title(movie_title_hu(movie))
    year = movie.get("year") or fallback_year
    return f"{title} ({year})" if year else title


def pick_main_movie_video(movie_dir: Path) -> Path | None:
    candidates: list[tuple[int, Path]] = []
    for p in movie_dir.rglob("*"):
        if not p.is_file() or p.suffix.lower() not in VIDEO_EXTS:
            continue
        rel = p.relative_to(movie_dir)
        if any(part.lower() in EXTRA_DIR_NAMES for part in rel.parts[:-1]):
            continue
        if SAMPLE_RE.search(p.stem) or p.stem.lower().endswith("-sample"):
            continue
        try:
            size = p.stat().st_size
        except OSError:
            size = 0
        candidates.append((size, p))
    if not candidates:
        return None
    candidates.sort(key=lambda x: x[0], reverse=True)
    return candidates[0][1]


def build_movie_nfo(movie: dict) -> ET.Element:
    root = ET.Element("movie")
    title = movie_title_hu(movie)
    original = movie.get("title_original") or title
    add_text(root, "title", title)
    add_text(root, "originaltitle", original)
    add_text(root, "sorttitle", title)
    if movie.get("year"):
        add_text(root, "year", movie["year"])
    add_text(root, "premiered", movie.get("premiered"))
    plot = movie.get("plot_hu") or movie.get("plot_en")
    add_text(root, "plot", plot)
    add_text(root, "outline", plot)
    if movie.get("runtime"):
        add_text(root, "runtime", movie["runtime"])
    for g in movie.get("genres") or []:
        add_text(root, "genre", g)
    for d in movie.get("directors") or []:
        add_text(root, "director", d)
    for s in movie.get("stars") or []:
        actor = ET.SubElement(root, "actor")
        add_text(actor, "name", s)
    if movie.get("imdb"):
        u = ET.SubElement(root, "uniqueid", {"type": "imdb", "default": "true"})
        u.text = str(movie["imdb"])
    if movie.get("poster_url"):
        thumb = ET.SubElement(root, "thumb", {"aspect": "poster"})
        thumb.text = poster_download_url(movie["poster_url"]) or movie["poster_url"]
    return root


def movie_rename_plan(movie_dir: Path, target_name: str, main_video: Path) -> list[dict]:
    plan: list[dict] = []
    # régi scene NFO -> .bak
    for f in sorted(movie_dir.iterdir()):
        if f.is_file() and f.suffix.lower() == ".nfo" and parse_scene_nfo(f):
            plan.append({
                "type": "scene-nfo",
                "old": f,
                "new": f.with_name(f.name + ".bak"),
            })
    # fő film fájl átnevezése a mappa nevére
    new_video = movie_dir / (target_name + main_video.suffix)
    if main_video.name != new_video.name:
        plan.append({
            "type": "movie-file",
            "old": main_video,
            "new": new_video,
        })
    # mappa átnevezése utolsó lépésként
    if movie_dir.name != target_name:
        plan.append({
            "type": "movie-dir",
            "old": movie_dir,
            "new": movie_dir.with_name(target_name),
        })
    return plan


def write_movie_metadata(
    movie_dir: Path, movie: dict, with_nfo: bool, with_images: bool, apply: bool,
    keep_existing: bool = False,
) -> None:
    created_paths: list[Path] = []
    changed = False
    downloaded = 0
    if with_nfo:
        movie_nfo = movie_dir / "movie.nfo"
        changed, is_new = write_xml_logged(
            movie_nfo, build_movie_nfo(movie), apply, keep_existing=keep_existing
        )
        if apply and is_new:
            created_paths.append(movie_nfo)
        print(f"NFO fájl: {'1 db (movie.nfo)' if changed else 'nincs változás (movie.nfo)'}")
    if with_images:
        poster = poster_download_url(movie.get("poster_url"))
        if poster:
            for name in ("poster.jpg", "folder.jpg"):
                dest = movie_dir / name
                if apply:
                    if download_file(poster, dest):
                        downloaded += 1
                        created_paths.append(dest)
                elif needs_download(dest):
                    downloaded += 1
        print(f"Képek: {downloaded} db")
    if apply and (changed or downloaded > 0 or created_paths):
        mark_changed()
    if apply and created_paths:
        now = datetime.now().isoformat(timespec="seconds")
        append_log([
            {"action": "create", "type": "movie-metadata", "path": str(p), "time": now}
            for p in created_paths
        ])


def read_imdb_id_from_nfo(path: Path) -> str | None:
    if not path.is_file():
        return None
    try:
        root = ET.parse(path).getroot()
    except Exception:
        return None
    for u in root.findall("uniqueid"):
        if (u.get("type") or "").lower() == "imdb" and u.text and u.text.strip().startswith("tt"):
            return u.text.strip()
    return None


def process_movie(movie_dir: Path, args) -> str:
    if not movie_dir.is_dir():
        print(f"Nem létező mappa: {movie_dir}")
        return "error"
    if args.only_new and movie_looks_done(movie_dir, args):
        print(f"\nFilm mappa: {movie_dir}")
        print("  Már kész (--only-new): kihagyva, nincs módosítás.")
        return "done"

    print(f"\n{'=' * 70}")
    print(f"Film mappa: {movie_dir}")
    print(f"Mód: {'VÉGREHAJTÁS' if args.apply else 'DRY-RUN (semmi nem módosul, használd a --apply kapcsolót)'}")

    main_video = pick_main_movie_video(movie_dir)
    if main_video is None:
        print("  KIHAGYVA: nincs feldolgozható videófájl a mappában.")
        return "skipped"

    parsed_title, year_hint = parse_movie_folder_name(movie_dir.name)
    title = args.title or parsed_title
    if args.year:
        year_hint = args.year

    imdb_id = args.imdb_id or read_imdb_id_from_nfo(movie_dir / "movie.nfo")
    entry = None
    if imdb_id:
        print(f"IMDb ID: {imdb_id} (megadva / movie.nfo-ból)")
        entry = find_imdb_by_id(imdb_id)
        if entry is None:
            cache_file = CACHE_DIR / f"movie_{imdb_id}.json"
            if args.refresh or not cache_file.exists():
                print("  HIBA: az IMDb adat nem kérhető le (hálózati hiba?), próbáld újra később.")
                return "error"
            entry = {"id": imdb_id}
    else:
        if not title:
            print("  KIHAGYVA: nem tudom kiolvasni a film címét a mappanévből.")
            return "skipped"
        print(f"Keresés: {title!r}" + (f" ({year_hint})" if year_hint else ""))
        entry = find_imdb_movie(title, year_hint)
        if not entry:
            print("  KIHAGYVA: nem sikerült azonosítani a filmet (--imdb-id).")
            return "skipped"

    # ha a felhasználó --title-t/--year-t adott meg, az legyen a magyar cím felülírás
    movie_hint = {"title_hu": args.title} if args.title else {}
    data = load_movie_metadata({**entry, **movie_hint}, refresh=args.refresh)

    target_name = build_movie_dir_name(data, year_hint)
    print(
        f"Azonosítva: {data.get('title_original')}"
        + (f" ({data.get('year')})" if data.get("year") else "")
        + f" [IMDb {data.get('imdb')}] -> célmappa: {target_name}"
    )

    plan = movie_rename_plan(movie_dir, target_name, main_video)
    if plan:
        print(f"\nTervezett átnevezések ({len(plan)} db):")
        for step in plan:
            old_rel = relative_to(step["old"], movie_dir)
            new_rel = relative_to(step["new"], movie_dir)
            print(f"  [{step['type']}] {old_rel}  ->  {new_rel}")
    else:
        print("\nNincs szükség átnevezésre, a szerkezet már rendben van.")

    if args.nfo or args.images:
        print("\nMetadata:")
        final_dir = movie_dir if movie_dir.name == target_name else movie_dir.with_name(target_name)
        if args.apply:
            if plan:
                apply_plan(plan, movie_dir)
                plan = []
            print(f"  Metadata írás ide: {final_dir}")
            write_movie_metadata(
                final_dir, data, args.nfo, args.images, apply=True,
                keep_existing=args.only_new,
            )
        else:
            print("  (dry-run) A fenti átnevezések után készülne:")
            write_movie_metadata(
                movie_dir, data, args.nfo, args.images, apply=False,
                keep_existing=args.only_new,
            )
    elif args.apply and plan:
        print("\nÁtnevezések végrehajtása...")
        apply_plan(plan, movie_dir)
    elif args.apply:
        print("\nNincs mit átnevezni.")

    if not args.apply:
        print("\nEz csak próba volt. Futtasd a --apply kapcsolóval a tényleges módosításhoz.")
    else:
        print("\nKész.")
    return "ok"


# --------------------------------------------------------------------------- #
# Main
# --------------------------------------------------------------------------- #

CANONICAL_DIR_RE = re.compile(r"^.+ \((?:19|20)\d{2}\)$")


def series_looks_done(show_dir: Path, args) -> bool:
    """True, ha a sorozat mappa- és fájlszerkezete már a script által készített
    végleges állapotban van (--only-new esetén ezt nem módosítjuk újra)."""
    if not CANONICAL_DIR_RE.match(show_dir.name):
        return False
    if args.nfo and not (show_dir / "tvshow.nfo").is_file():
        return False
    if args.images and not (
        (show_dir / "poster.jpg").is_file() or (show_dir / "folder.jpg").is_file()
    ):
        return False

    def video_ok(f: Path) -> bool:
        if not f.stem.startswith(show_dir.name + " - S"):
            return False
        parsed = parse_episode_tag(f.stem)
        if not parsed:
            return False
        single = len(parsed[1]) == 1
        if args.nfo and single and not f.with_suffix(".nfo").is_file():
            return False
        if args.images and single and not f.with_name(f.stem + "-thumb.jpg").is_file():
            return False
        return True

    for f in show_dir.iterdir():
        if f.is_file() and f.suffix.lower() in VIDEO_EXTS and not video_ok(f):
            return False
    for num, sdir in iter_season_dirs(show_dir):
        if sdir.name != f"Season {num:02d}":
            return False
        for f in sdir.iterdir():
            if f.is_file() and f.suffix.lower() in VIDEO_EXTS and not video_ok(f):
                return False
    return True


def movie_looks_done(movie_dir: Path, args) -> bool:
    """True, ha a film mappa- és fájlszerkezete már kész (--only-new)."""
    if not CANONICAL_DIR_RE.match(movie_dir.name):
        return False
    if args.nfo and not (movie_dir / "movie.nfo").is_file():
        return False
    if args.images and not (
        (movie_dir / "poster.jpg").is_file() or (movie_dir / "folder.jpg").is_file()
    ):
        return False
    main_video = pick_main_movie_video(movie_dir)
    if main_video is None or main_video.name != movie_dir.name + main_video.suffix:
        return False
    for f in movie_dir.iterdir():
        if f.is_file() and f.suffix.lower() == ".nfo" and f.name != "movie.nfo":
            return False
    return True


def has_videos(folder: Path) -> bool:
    try:
        for p in folder.rglob("*"):
            if p.is_file() and p.suffix.lower() in VIDEO_EXTS:
                return True
    except OSError:
        return False
    return False


def discover_shows(root: Path) -> list[Path]:
    shows = []
    try:
        children = sorted(root.iterdir())
    except OSError as exc:
        print(f"Nem olvasható mappa: {root} ({exc})")
        return shows
    for d in children:
        if not d.is_dir() or d.name.startswith((".", "@")):
            continue
        if has_videos(d):
            shows.append(d)
    return shows


def discover_movies(root: Path) -> list[Path]:
    movies = []
    try:
        children = sorted(root.iterdir())
    except OSError as exc:
        print(f"Nem olvasható mappa: {root} ({exc})")
        return movies
    for d in children:
        if not d.is_dir() or d.name.startswith((".", "@")):
            continue
        if pick_main_movie_video(d) is not None:
            movies.append(d)
    for f in children:
        if f.is_file() and f.suffix.lower() in VIDEO_EXTS and not SAMPLE_RE.search(f.stem):
            print(f"FIGYELEM: a FILMEK mappában közvetlenül van videófájl (nem mappa), kihagyva: {f.name}")
    return movies


def looks_like_series(folder: Path) -> bool:
    if (folder / "tvshow.nfo").is_file():
        return True
    if iter_season_dirs(folder):
        return True
    try:
        for p in folder.rglob("*"):
            if p.is_file() and p.suffix.lower() in VIDEO_EXTS and EP_RE.search(p.stem):
                return True
    except OSError:
        return False
    return False


def process_show(show_dir: Path, args) -> str:
    if not show_dir.is_dir():
        print(f"Nem létező mappa: {show_dir}")
        return "error"
    if args.only_new and series_looks_done(show_dir, args):
        print(f"\nSorozat mappa: {show_dir}")
        print("  Már kész (--only-new): kihagyva, nincs módosítás.")
        return "done"

    print(f"\n{'=' * 70}")
    print(f"Sorozat mappa: {show_dir}")
    print(f"Mód: {'VÉGREHAJTÁS' if args.apply else 'DRY-RUN (semmi nem módosul, használd a --apply kapcsolót)'}")

    parsed_name, year_hint = parse_folder_name(show_dir.name)
    query_name = args.title or parsed_name
    if args.year:
        year_hint = args.year

    tvmaze_id = args.tvmaze_id or read_tvmaze_id_from_nfo(show_dir / "tvshow.nfo")
    if tvmaze_id:
        print(f"TVmaze ID: {tvmaze_id} (megadva / tvshow.nfo-ból)")
    else:
        if not query_name:
            print("  KIHAGYVA: nem tudom kiolvasni a sorozat nevét a mappanévből.")
            return "skipped"
        print(f"Keresés: {query_name!r}" + (f" ({year_hint})" if year_hint else ""))
        try:
            found = find_tvmaze_show(query_name, year_hint)
        except Exception as exc:
            print(f"  HIBA a keresés közben: {exc}")
            return "error"
        if not found:
            print("  KIHAGYVA: nem sikerült azonosítani a sorozatot (--tvmaze-id / --title).")
            return "skipped"
        tvmaze_id = found["id"]

    try:
        meta = load_metadata(tvmaze_id, refresh=args.refresh)
    except Exception as exc:
        print(f"  HIBA a metadata letöltésekor: {exc}")
        return "error"

    show = meta["show"]
    show_name = build_show_dir_name(show, year_hint)
    p_year = premiered_year(show)
    print(
        f"Azonosítva: {show.get('name')}"
        + (f" ({p_year})" if p_year else "")
        + f" [TVmaze {show.get('id')}] -> célmappa: {show_name}"
    )
    hu_titles = meta.get("hu_titles") or {}
    if hu_titles:
        print(f"Magyar epizódcímek: {len(hu_titles)} db ({meta.get('hu_page') or 'magyar Wikipédia'})")
    else:
        print("Magyar epizódcímek: nincs (angol címek maradnak)")

    plan = rename_plan(show_dir, meta, show_name)
    if plan:
        print(f"\nTervezett átnevezések ({len(plan)} db):")
        for step in plan:
            old_rel = relative_to(step["old"], show_dir)
            new_rel = relative_to(step["new"], show_dir)
            print(f"  [{step['type']}] {old_rel}  ->  {new_rel}")
    else:
        print("\nNincs szükség átnevezésre, a szerkezet már rendben van.")

    if args.nfo or args.images:
        print("\nMetadata:")
        final_show_dir = show_dir
        if show_dir.name != show_name:
            final_show_dir = show_dir.with_name(show_name)
        if args.apply:
            # előbb átnevezés, aztán metadata a végleges mappába
            if plan:
                apply_plan(plan, show_dir)
                plan = []
            print(f"  Metadata írás ide: {final_show_dir}")
            write_metadata(
                final_show_dir, meta, args.nfo, args.images, apply=True,
                keep_existing=args.only_new,
            )
        else:
            print("  (dry-run) A fenti átnevezések után készülne:")
            # dry-run: csak összeszámolás, írás nélkül a jelenlegi szerkezeten
            write_metadata(
                show_dir, meta, args.nfo, args.images, apply=False,
                keep_existing=args.only_new,
            )
    elif args.apply and plan:
        print("\nÁtnevezések végrehajtása...")
        apply_plan(plan, show_dir)
    elif args.apply:
        print("\nNincs mit átnevezni.")

    if not args.apply:
        print("\nEz csak próba volt. Futtasd a --apply kapcsolóval a tényleges módosításhoz.")
    else:
        print("\nKész.")
    return "ok"


def jellyfin_config_path(args) -> Path:
    raw = getattr(args, "jellyfin_config", None) or os.environ.get("JELLYFIN_CONFIG")
    if raw:
        p = Path(raw).expanduser()
        return p if p.is_absolute() else (Path.cwd() / p)
    return JELLYFIN_CONFIG_FILE


def load_jellyfin_settings(args) -> tuple[str | None, str | None]:
    cfg: dict = {}
    cfg_path = jellyfin_config_path(args)
    if cfg_path.is_file():
        try:
            cfg = json.loads(cfg_path.read_text(encoding="utf-8"))
        except Exception as exc:
            print(f"FIGYELEM: {cfg_path} olvasási hiba: {exc}")
            cfg = {}
    url = (
        args.jellyfin_url or os.environ.get("JELLYFIN_URL")
        or cfg.get("url") or cfg.get("jellyfin_url")
    )
    key = (
        args.jellyfin_api_key or os.environ.get("JELLYFIN_API_KEY")
        or cfg.get("api_key") or cfg.get("jellyfin_api_key")
    )
    return (
        str(url).strip().rstrip("/") if url else None,
        str(key).strip() if key else None,
    )


def trigger_jellyfin_refresh(url: str, api_key: str) -> bool:
    """Jellyfin Library/Refresh hívás API kulccsal (csak módosítás után).

    Jellyfin 12-ben az X-Emby-Token már nem működik, ott az
    'Authorization: MediaBrowser Token="..."' kell; régebbi verziónál
    viszont a legacy X-Emby-Token a biztos. Előbb az újat próbáljuk,
    401/403 esetén a régivel is.
    """
    base = url.rstrip("/")
    endpoint = base + "/Library/Refresh"
    key = api_key.replace('"', "")
    full_auth = (
        'MediaBrowser Client="SynodashScript", Device="Synology NAS", '
        f'DeviceId="synodash-metadata-script", Version="1.0", Token="{key}"'
    )
    variants = [
        (endpoint, {"Authorization": full_auth}),
        (endpoint, {"Authorization": f'MediaBrowser Token="{key}"'}),
        (endpoint + "?" + urllib.parse.urlencode({"ApiKey": api_key}), {}),
        (endpoint, {"X-Emby-Token": api_key}),
    ]
    last_err = "ismeretlen hiba"
    for target, extra in variants:
        headers = {"Accept": "application/json", "User-Agent": USER_AGENT}
        headers.update(extra)
        req = urllib.request.Request(target, data=b"", method="POST", headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=30) as resp:
                if 200 <= resp.status < 300:
                    print(f"Jellyfin könyvtár-frissítés elindítva: POST {endpoint}")
                    return True
                last_err = f"HTTP {resp.status}"
        except urllib.error.HTTPError as exc:
            last_err = f"HTTP {exc.code}"
            if exc.code in (401, 403):
                continue
            break
        except Exception as exc:
            last_err = str(exc)
            break
    version = ""
    try:
        with urllib.request.urlopen(base + "/System/Info/Public", timeout=10) as resp:
            info = json.loads(resp.read().decode("utf-8", "replace"))
            version = str(info.get("Version") or "")
    except Exception:
        pass
    suffix = f", Jellyfin verzió: {version}" if version else ""
    print(f"FIGYELEM: Jellyfin Library/Refresh sikertelen: {last_err} ({endpoint}{suffix})")
    if last_err in ("HTTP 401", "HTTP 403"):
        print(
            "  Ellenőrizd a Jellyfin API kulcsot (Dashboard -> API Keys), és hogy a szerver "
            "12.x-nél az 'Authorization: MediaBrowser Token=...' fejlécet fogadja-e."
        )
    return False


def main() -> int:
    global CACHE_DIR, LOG_FILE, LIBRARY_DIR, MOVIES_DIR, QB_ENV_FILE
    parser = argparse.ArgumentParser(
        description="Univerzális sorozat + film átnevező és NFO/kép generátor (TVmaze, IMDb, magyar Wikipédia)"
    )
    parser.add_argument(
        "folder", nargs="?",
        help="Sorozat vagy film mappa, vagy a SOROZATOK / FILMEK / gyökér mappa (alapból mindent feldolgoz)",
    )
    parser.add_argument("--all", action="store_true", help="A SOROZATOK és FILMEK mappa összes sorozatának/filmjének feldolgozása")
    parser.add_argument("--apply", action="store_true", help="Tényleges módosítás (alapból dry-run)")
    parser.add_argument("--nfo", action="store_true", help="Helyi Kodi/Jellyfin NFO fájlok készítése")
    parser.add_argument("--images", action="store_true", help="Borító és epizód/kép letöltése (TVmaze / IMDb)")
    parser.add_argument("--refresh", action="store_true", help="Metadata cache újratöltése netről")
    parser.add_argument(
        "--only-new", "--skip-done", action="store_true", dest="only_new",
        help="A már kész sorozatokat/filmeket és meglévő NFO fájlokat nem módosítja újra, csak az újakat dolgozza fel",
    )
    parser.add_argument("--undo", action="store_true", help="Legutóbbi átnevezések/generált fájlok visszavonása")
    parser.add_argument("--tvmaze-id", type=int, help="TVmaze sorozat ID kényszerítése (csak egy mappánál)")
    parser.add_argument("--imdb-id", help="IMDb film ID kényszerítése, pl. tt2294629 (csak egy mappánál)")
    parser.add_argument("--title", help="Keresési cím felülírása (csak egy mappánál)")
    parser.add_argument("--year", type=int, help="Évszám felülírása a kereséshez (csak egy mappánál)")
    parser.add_argument(
        "--jellyfin-url",
        help="Jellyfin szerver URL a Library/Refresh híváshoz, pl. http://192.0.2.10:8096 "
             "(vagy JELLYFIN_URL env / jellyfin_config.json)",
    )
    parser.add_argument(
        "--jellyfin-api-key",
        help="Jellyfin API kulcs (vagy JELLYFIN_API_KEY env / jellyfin_config.json)",
    )
    parser.add_argument(
        "--jellyfin-config",
        metavar="PATH",
        help="Jellyfin config JSON útvonala (alapból jellyfin_config.json a script mellett; env: JELLYFIN_CONFIG)",
    )
    parser.add_argument(
        "--no-jellyfin-refresh", action="store_true",
        help="Ne hívja a Jellyfin Library/Refresh végpontot akkor sem, ha be van állítva",
    )
    parser.add_argument(
        "--library-root", metavar="PATH",
        help="Médiatár gyökér (benne FILMEK és SOROZATOK; alapból a script mappája; env: JELLYFIN_LIBRARY_ROOT)",
    )
    parser.add_argument(
        "--cache-dir", metavar="PATH",
        help="Metadata cache mappa (alapból metadata_cache a script mellett; env: JELLYFIN_CACHE_DIR)",
    )
    parser.add_argument(
        "--log-file", metavar="PATH",
        help="Átnevezési napló (alapból rename_log.json a script mellett; env: JELLYFIN_RENAME_LOG)",
    )
    parser.add_argument(
        "--qb-env", metavar="PATH",
        help="qBittorrent env fájl (alapból qbittorrent.env a script mellett vagy /root/.qbittorrent.env; env: QB_ENV_FILE)",
    )
    parser.add_argument(
        "--no-qbittorrent", action="store_true",
        help="qBittorrent Web API használatának kikapcsolása (minden átnevezés fájlrendszeren)",
    )
    args = parser.parse_args()

    if args.library_root:
        root = Path(args.library_root).expanduser().resolve()
        LIBRARY_DIR = root / "SOROZATOK"
        MOVIES_DIR = root / "FILMEK"
    if args.cache_dir:
        CACHE_DIR = Path(args.cache_dir).expanduser().resolve()
    if args.log_file:
        LOG_FILE = Path(args.log_file).expanduser().resolve()
    if args.qb_env:
        QB_ENV_FILE = Path(args.qb_env).expanduser().resolve()
    if args.no_qbittorrent:
        os.environ["QB_DISABLE"] = "1"

    if args.undo:
        return undo()

    overrides = bool(args.tvmaze_id or args.imdb_id or args.title or args.year)
    targets: list[tuple[str, Path]] = []  # ("series" | "movie", mappa)

    def add_root(root: Path, kind: str) -> None:
        if not root.is_dir():
            return
        if kind == "series":
            targets.extend(("series", d) for d in discover_shows(root))
        else:
            targets.extend(("movie", d) for d in discover_movies(root))

    if args.folder:
        p = Path(args.folder)
        candidates = [p] if p.is_absolute() else [Path.cwd() / p, LIBRARY_DIR.parent / p, SCRIPT_DIR / p]
        resolved = next((c for c in candidates if c.is_dir()), None)
        if resolved is None:
            print(f"Nem létező mappa: {args.folder}")
            return 1
        r = resolved.resolve()
        if r == SCRIPT_DIR.resolve() or r == LIBRARY_DIR.parent.resolve():
            add_root(LIBRARY_DIR, "series")
            add_root(MOVIES_DIR, "movie")
        elif (LIBRARY_DIR.is_dir() and r == LIBRARY_DIR.resolve()) or resolved.name.lower() == "sorozatok":
            add_root(resolved, "series")
        elif (MOVIES_DIR.is_dir() and r == MOVIES_DIR.resolve()) or resolved.name.lower() == "filmek":
            add_root(resolved, "movie")
        else:
            if args.imdb_id:
                kind = "movie"
            elif args.tvmaze_id:
                kind = "series"
            else:
                kind = "series" if looks_like_series(resolved) else "movie"
            targets = [(kind, resolved)]
    else:
        if not LIBRARY_DIR.is_dir() and not MOVIES_DIR.is_dir():
            print(f"Nem találom a SOROZATOK / FILMEK mappát: {LIBRARY_DIR.parent}")
            return 1
        add_root(LIBRARY_DIR, "series")
        add_root(MOVIES_DIR, "movie")

    if not targets:
        print("Nem találtam feldolgozható sorozat vagy film mappát.")
        return 1

    if overrides and len(targets) > 1:
        print("A --tvmaze-id / --imdb-id / --title / --year csak egy konkrét mappa megadásával használható.")
        return 1

    series_n = sum(1 for k, _ in targets if k == "series")
    movie_n = len(targets) - series_n
    print(f"Feldolgozandó tételek: {len(targets)} db ({series_n} sorozat, {movie_n} film)")

    stats = {"series": [0, 0, 0, 0], "movie": [0, 0, 0, 0]}  # ok, már kész, kihagyva, hiba
    result_idx = {"ok": 0, "done": 1, "skipped": 2, "error": 3}
    for kind, target in targets:
        try:
            if kind == "series":
                result = process_show(target, args)
            else:
                result = process_movie(target, args)
        except Exception as exc:  # egy tétel hibája ne állítsa meg a többit
            print(f"  HIBA ({target.name}): {exc}")
            result = "error"
        stats[kind][result_idx.get(result, 3)] += 1

    if len(targets) > 1 or any(stats[k][1] or stats[k][2] or stats[k][3] for k in stats):
        print(f"\n{'=' * 70}")
        print(
            f"Összegzés: sorozat {stats['series'][0]} feldolgozva / {stats['series'][1]} már kész / "
            f"{stats['series'][2]} kihagyva / {stats['series'][3]} hiba; "
            f"film {stats['movie'][0]} feldolgozva / {stats['movie'][1]} már kész / "
            f"{stats['movie'][2]} kihagyva / {stats['movie'][3]} hiba"
        )

    if args.apply and not args.no_jellyfin_refresh:
        jf_url, jf_key = load_jellyfin_settings(args)
        if jf_url and jf_key:
            if _CHANGED:
                trigger_jellyfin_refresh(jf_url, jf_key)
            else:
                print("\nNincs fájlváltozás, Jellyfin frissítés nem szükséges.")
        elif jf_url and not jf_key:
            print(
                "\nFIGYELEM: Jellyfin URL meg van adva, de API kulcs hiányzik "
                "(--jellyfin-api-key / JELLYFIN_API_KEY / jellyfin_config.json)."
            )
        elif jf_key and not jf_url:
            print(
                "\nFIGYELEM: Jellyfin API kulcs meg van adva, de URL hiányzik "
                "(--jellyfin-url / JELLYFIN_URL / jellyfin_config.json)."
            )
        else:
            if _CHANGED:
                print(
                    "\nJellyfin frissítés nincs beállítva "
                    "(JELLYFIN_URL / JELLYFIN_API_KEY vagy jellyfin_config.json) – "
                    "ha kell, indítsd újra kézzel a Jellyfin könyvtár szkennelést (Scan All Libraries)."
                )
            else:
                print(
                    "\nJellyfin frissítés nincs beállítva "
                    "(JELLYFIN_URL / JELLYFIN_API_KEY vagy jellyfin_config.json)."
                )
    elif args.apply and args.no_jellyfin_refresh and _CHANGED:
        print("\nJellyfin frissítés kihagyva (--no-jellyfin-refresh).")
    return 0 if not any(stats[k][3] for k in stats) else 1


if __name__ == "__main__":
    raise SystemExit(main())
