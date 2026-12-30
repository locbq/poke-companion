#!/usr/bin/env python3
"""
Builds all 9 offline Pokémon generation assets (#0001-#1025) for Poke Companion:
  - assets/gen{1..9}_pokedex.json  (compact canonical metadata, slugs, types, catch rates, cross-gen evolutions)
  - assets/gen{1..9}_sprites.bin   (compact PKSP v1 zlib-compressed 2D pixel art for 1,025 normal + 1,025 shiny)
  - assets/items_sprites.bin       (official PokéAPI PokéMart item sprites)
  - assets/types/<type>.png        (official Gen IX Scarlet & Violet type badge PNGs for all 18 types)

Sprite sources:
  - Gen 1-5 (#0001-#0649): Official PokeAPI 2D pixel sprites
  - Gen 6-9 (#0650-#1025): Showdown Gen 5-style 2D pixel sprites (gen5 / gen5-shiny),
                           falling back to PokeAPI sprites -> HOME -> official artwork

Usage:
  python3 scripts/build_all_assets.py [--skip-sprites] [--cache-dir ~/.cache/poke_all_assets_cache]
"""

import argparse
import concurrent.futures
import hashlib
import io
import json
import os
import re
import struct
import subprocess
import sys
import threading
import unicodedata
import uuid
import zlib
from pathlib import Path

try:
    from PIL import Image  # type: ignore
except ImportError:
    Image = None

ROOT = Path(__file__).resolve().parent.parent
ASSETS_DIR = ROOT / "assets"

GENERATIONS = [
    (1, "Kanto", 1, 151),
    (2, "Johto", 152, 251),
    (3, "Hoenn", 252, 386),
    (4, "Sinnoh", 387, 493),
    (5, "Unova", 494, 649),
    (6, "Kalos", 650, 721),
    (7, "Alola", 722, 809),
    (8, "Galar", 810, 905),
    (9, "Paldea", 906, 1025),
]

# Ultra Beasts (#793-#799, #803-#806) and Paradox Pokémon (#984-#995, #1005-#1006, #1009-#1010, #1020-#1023)
# PokeAPI marks these as is_legendary=false / is_mythical=false, so we explicitly classify them as
# Legendary-tier (excluded from starters, Legendary wild spawn tier, 16-min flee timeout).
ULTRA_BEAST_IDS = {793, 794, 795, 796, 797, 798, 799, 803, 804, 805, 806}
PARADOX_IDS = {
    984, 985, 986, 987, 988, 989, 990, 991, 992, 993, 994, 995,
    1005, 1006, 1009, 1010, 1020, 1021, 1022, 1023,
}

# Valid PokéMart evolution item keys (must match src/game/shop.rs SHOP_CATALOG)
VALID_SHOP_EVO_ITEMS = {
    "fire_stone",
    "water_stone",
    "thunder_stone",
    "leaf_stone",
    "moon_stone",
    "sun_stone",
    "prism_stone",
    "link_cable",
    "kings_rock",
    "metal_coat",
    "dragon_scale",
    "upgrade",
    "deep_sea_tooth",
    "deep_sea_scale",
    "protector",
    "electirizer",
    "magmarizer",
    "dubious_disc",
    "reaper_cloth",
    "prism_scale",
    "sachet",
    "whipped_dream",
}

TRADE_HELD_ITEM_MAP = {
    "kings_rock": "kings_rock",
    "metal_coat": "metal_coat",
    "dragon_scale": "dragon_scale",
    "up_grade": "upgrade",
    "upgrade": "upgrade",
    "deep_sea_tooth": "deep_sea_tooth",
    "deep_sea_scale": "deep_sea_scale",
    "protector": "protector",
    "electirizer": "electirizer",
    "magmarizer": "magmarizer",
    "dubious_disc": "dubious_disc",
    "reaper_cloth": "reaper_cloth",
    "prism_scale": "prism_scale",
    "sachet": "sachet",
    "whipped_dream": "whipped_dream",
}

# Official PokéAPI item sprites for all 49 PokéMart items (id, shop_key, pokeapi_item_slug)
SHOP_ITEM_SPRITES = [
    (1, "poke_ball", "poke-ball"),
    (2, "great_ball", "great-ball"),
    (3, "ultra_ball", "ultra-ball"),
    (4, "fire_stone", "fire-stone"),
    (5, "water_stone", "water-stone"),
    (6, "thunder_stone", "thunder-stone"),
    (7, "leaf_stone", "leaf-stone"),
    (8, "moon_stone", "moon-stone"),
    (9, "sun_stone", "sun-stone"),
    (10, "prism_stone", "shiny-stone"),
    (11, "link_cable", "linking-cord"),
    (12, "everstone", "everstone"),
    (13, "kings_rock", "kings-rock"),
    (14, "metal_coat", "metal-coat"),
    (15, "dragon_scale", "dragon-scale"),
    (16, "upgrade", "up-grade"),
    (17, "deep_sea_tooth", "deep-sea-tooth"),
    (18, "deep_sea_scale", "deep-sea-scale"),
    (19, "protector", "protector"),
    (20, "electirizer", "electirizer"),
    (21, "magmarizer", "magmarizer"),
    (22, "dubious_disc", "dubious-disc"),
    (23, "reaper_cloth", "reaper-cloth"),
    (24, "prism_scale", "prism-scale"),
    (25, "sachet", "sachet"),
    (26, "whipped_dream", "whipped-dream"),
    (27, "master_ball", "master-ball"),
    (28, "premier_ball", "premier-ball"),
    (29, "heal_ball", "heal-ball"),
    (30, "net_ball", "net-ball"),
    (31, "dive_ball", "dive-ball"),
    (32, "nest_ball", "nest-ball"),
    (33, "repeat_ball", "repeat-ball"),
    (34, "timer_ball", "timer-ball"),
    (35, "luxury_ball", "luxury-ball"),
    (36, "quick_ball", "quick-ball"),
    (37, "dusk_ball", "dusk-ball"),
    (38, "dream_ball", "dream-ball"),
    (39, "beast_ball", "beast-ball"),
    (40, "fast_ball", "fast-ball"),
    (41, "level_ball", "level-ball"),
    (42, "lure_ball", "lure-ball"),
    (43, "heavy_ball", "heavy-ball"),
    (44, "love_ball", "love-ball"),
    (45, "friend_ball", "friend-ball"),
    (46, "moon_ball", "moon-ball"),
    (47, "safari_ball", "safari-ball"),
    (48, "sport_ball", "sport-ball"),
    (49, "cherish_ball", "cherish-ball"),
]

# Official PokéAPI Gen IX (Scarlet & Violet) type badge PNGs (pokeapi_type_id, canonical_key)
POKEMON_TYPE_BADGES = [
    (1, "normal"),
    (2, "fighting"),
    (3, "flying"),
    (4, "poison"),
    (5, "ground"),
    (6, "rock"),
    (7, "bug"),
    (8, "ghost"),
    (9, "steel"),
    (10, "fire"),
    (11, "water"),
    (12, "grass"),
    (13, "electric"),
    (14, "psychic"),
    (15, "ice"),
    (16, "dragon"),
    (17, "dark"),
    (18, "fairy"),
]

# Explicit branched & special cross-gen evolution overrides so EVERY branch is cleanly reachable
# using existing PokéMart stones, Link Cable, or multi-choice level evolutions.
EVOLUTION_OVERRIDES = {
    # Gloom -> Vileplume (Leaf Stone) | Bellossom (Sun Stone)
    44: [
        {"to": 45, "trigger": "item", "item": "leaf_stone"},
        {"to": 182, "trigger": "item", "item": "sun_stone"},
    ],
    # Primeape -> Annihilape
    57: [{"to": 979, "trigger": "level", "level": 38}],
    # Poliwhirl -> Poliwrath (Water Stone) | Politoed (King's Rock)
    61: [
        {"to": 62, "trigger": "item", "item": "water_stone"},
        {"to": 186, "trigger": "item", "item": "kings_rock"},
    ],
    # Slowpoke -> Slowbro (Lv 37) | Slowking (King's Rock)
    79: [
        {"to": 80, "trigger": "level", "level": 37},
        {"to": 199, "trigger": "item", "item": "kings_rock"},
    ],
    # Scyther -> Scizor (Metal Coat) | Kleavor (Prism Stone)
    123: [
        {"to": 212, "trigger": "item", "item": "metal_coat"},
        {"to": 900, "trigger": "item", "item": "prism_stone"},
    ],
    # Eevee -> All 8 Eeveelutions reachable via stones
    133: [
        {"to": 134, "trigger": "item", "item": "water_stone"},
        {"to": 135, "trigger": "item", "item": "thunder_stone"},
        {"to": 136, "trigger": "item", "item": "fire_stone"},
        {"to": 196, "trigger": "item", "item": "sun_stone"},
        {"to": 197, "trigger": "item", "item": "moon_stone"},
        {"to": 470, "trigger": "item", "item": "leaf_stone"},
        {"to": 471, "trigger": "item", "item": "prism_stone"},
        {"to": 700, "trigger": "item", "item": "prism_stone"},
    ],
    # Girafarig -> Farigiraf
    203: [{"to": 981, "trigger": "level", "level": 32}],
    # Dunsparce -> Dudunsparce
    206: [{"to": 982, "trigger": "level", "level": 32}],
    # Qwilfish -> Overqwil
    211: [{"to": 904, "trigger": "item", "item": "prism_stone"}],
    # Sneasel -> Weavile (Moon Stone) | Sneasler (Prism Stone)
    215: [
        {"to": 461, "trigger": "item", "item": "moon_stone"},
        {"to": 903, "trigger": "item", "item": "prism_stone"},
    ],
    # Ursaring -> Ursaluna (Moon Stone)
    217: [{"to": 901, "trigger": "item", "item": "moon_stone"}],
    # Stantler -> Wyrdeer
    234: [{"to": 899, "trigger": "item", "item": "prism_stone"}],
    # Tyrogue -> Hitmonlee | Hitmonchan | Hitmontop (all selectable at Lv 20)
    236: [
        {"to": 106, "trigger": "level", "level": 20},
        {"to": 107, "trigger": "level", "level": 20},
        {"to": 237, "trigger": "level", "level": 20},
    ],
    # Wurmple -> Silcoon | Cascoon (both selectable at Lv 7)
    265: [
        {"to": 266, "trigger": "level", "level": 7},
        {"to": 268, "trigger": "level", "level": 7},
    ],
    # Kirlia -> Gardevoir (Lv 30) | Gallade (Prism Stone)
    281: [
        {"to": 282, "trigger": "level", "level": 30},
        {"to": 475, "trigger": "item", "item": "prism_stone"},
    ],
    # Nincada -> Ninjask | Shedinja (both selectable at Lv 20)
    290: [
        {"to": 291, "trigger": "level", "level": 20},
        {"to": 292, "trigger": "level", "level": 20},
    ],
    # Feebas -> Milotic (Prism Scale)
    349: [{"to": 350, "trigger": "item", "item": "prism_scale"}],
    # Snorunt -> Glalie (Lv 42) | Froslass (Prism Stone)
    361: [
        {"to": 362, "trigger": "level", "level": 42},
        {"to": 478, "trigger": "item", "item": "prism_stone"},
    ],
    # Clamperl -> Huntail (Deep Sea Tooth) | Gorebyss (Deep Sea Scale)
    366: [
        {"to": 367, "trigger": "item", "item": "deep_sea_tooth"},
        {"to": 368, "trigger": "item", "item": "deep_sea_scale"},
    ],
    # Burmy -> Wormadam | Mothim (both selectable at Lv 20)
    412: [
        {"to": 413, "trigger": "level", "level": 20},
        {"to": 414, "trigger": "level", "level": 20},
    ],
    # Basculin -> Basculegion
    550: [{"to": 902, "trigger": "item", "item": "prism_stone"}],
    # Bisharp -> Kingambit
    625: [{"to": 983, "trigger": "level", "level": 58}],
    # Cosmoem -> Solgaleo | Lunala (both selectable at Lv 53)
    790: [
        {"to": 791, "trigger": "level", "level": 53},
        {"to": 792, "trigger": "level", "level": 53},
    ],
    # Applin -> Flapple (Leaf Stone) | Appletun (Sun Stone) | Dipplin (Prism Stone)
    840: [
        {"to": 841, "trigger": "item", "item": "leaf_stone"},
        {"to": 842, "trigger": "item", "item": "sun_stone"},
        {"to": 1011, "trigger": "item", "item": "prism_stone"},
    ],
    # Duraludon -> Archaludon
    884: [{"to": 1018, "trigger": "item", "item": "prism_stone"}],
    # Kubfu -> Urshifu
    891: [{"to": 892, "trigger": "item", "item": "prism_stone"}],
    # Charcadet -> Armarouge (Fire Stone) | Ceruledge (Moon Stone)
    935: [
        {"to": 936, "trigger": "item", "item": "fire_stone"},
        {"to": 937, "trigger": "item", "item": "moon_stone"},
    ],
    # Gimmighoul -> Gholdengo
    999: [{"to": 1000, "trigger": "item", "item": "prism_stone"}],
    # Dipplin -> Hydrapple
    1011: [{"to": 1019, "trigger": "level", "level": 42}],
}


def gen_for_id(pid: int) -> tuple[int, str]:
    for gen_num, region, start_id, end_id in GENERATIONS:
        if start_id <= pid <= end_id:
            return gen_num, region
    raise ValueError(f"Unknown species id {pid}")


def normalize_evo_item(raw_name: str) -> str:
    slug = raw_name.strip().lower().replace("-", "_")
    if slug in {"fire_stone", "water_stone", "thunder_stone", "leaf_stone", "moon_stone", "sun_stone"}:
        return slug
    if slug in TRADE_HELD_ITEM_MAP:
        return TRADE_HELD_ITEM_MAP[slug]
    return "prism_stone"


def to_showdown_slug(display_name: str) -> str:
    """Converts a canonical English species name to Pokémon Showdown's sprite ID slug."""
    # Strip accents (Flabébé -> Flabebe)
    nfkd = unicodedata.normalize("NFKD", display_name)
    ascii_only = "".join(ch for ch in nfkd if not unicodedata.combining(ch))
    return re.sub(r"[^a-z0-9]", "", ascii_only.lower())


def clean_display_name(sp_json: dict, fallback_raw: str) -> str:
    for entry in sp_json.get("names", []):
        if entry.get("language", {}).get("name") == "en":
            name = entry.get("name", "").strip()
            if name:
                name = name.replace("♀", "-F").replace("♂", "-M")
                # Normalize accented letters like Flabébé -> Flabebe for universal terminal/GUI font safety
                nfkd = unicodedata.normalize("NFKD", name)
                ascii_name = "".join(ch for ch in nfkd if not unicodedata.combining(ch))
                return ascii_name
    return "-".join(part.capitalize() for part in fallback_raw.split("-"))


def clean_flavor_text(sp_json: dict, primary_type: str, region: str) -> str:
    entries = sp_json.get("flavor_text_entries", [])
    # Prefer the most recent English flavor entry for crisp modern descriptions, falling back to first
    en_texts = []
    for entry in entries:
        if entry.get("language", {}).get("name") == "en":
            txt = entry.get("flavor_text", "")
            txt = re.sub(r"[\n\r\x0c]+", " ", txt)
            txt = " ".join(txt.split())
            # Normalize curly quotes/dashes to clean ASCII
            txt = (
                txt.replace("\u2019", "'")
                .replace("\u2018", "'")
                .replace("\u201c", '"')
                .replace("\u201d", '"')
                .replace("\u2014", " - ")
                .replace("\u2013", "-")
                .replace("\u00e9", "e")
            )
            if txt:
                en_texts.append(txt)
    if en_texts:
        # Pick a concise, non-all-caps entry (prefer <= 120 chars if available)
        for txt in reversed(en_texts):
            if not txt.isupper() and len(txt) <= 130:
                return txt
        for txt in reversed(en_texts):
            if not txt.isupper():
                return txt
        return en_texts[-1]
    return f"A {primary_type} Pokemon from {region}."


def extract_id_from_url(url: str | None) -> int | None:
    if not url:
        return None
    parts = url.rstrip("/").rsplit("/", 1)
    if len(parts) == 2 and parts[1].isdigit():
        return int(parts[1])
    return None


def _write_bytes_atomic(dest: Path, data: bytes) -> None:
    suffix = f".{os.getpid()}.{threading.get_ident()}.{uuid.uuid4().hex[:8]}.tmp"
    tmp = dest.with_name(dest.name + suffix)
    try:
        tmp.write_bytes(data)
        os.replace(tmp, dest)
    except Exception:
        try:
            tmp.unlink(missing_ok=True)
        except OSError:
            pass
        raise


def curl_cached(url: str, cache_dir: Path, ext: str = ".dat", allow_404: bool = False) -> bytes | None:
    key = hashlib.sha256(url.encode("utf-8")).hexdigest()[:24]
    cache_path = cache_dir / f"{key}{ext}"
    miss_path = cache_dir / f"{key}.404"
    if cache_path.is_file():
        return cache_path.read_bytes()
    if allow_404 and miss_path.is_file():
        return None

    res = subprocess.run(
        ["curl", "-sS", "-L", "--retry", "3", "--retry-delay", "1", "--max-time", "25", "-w", "\n%{http_code}", url],
        capture_output=True,
    )
    if res.returncode != 0:
        if allow_404:
            return None
        raise RuntimeError(f"curl failed ({res.returncode}) for {url}: {res.stderr.decode('utf-8', 'replace')}")

    stdout = res.stdout
    nl = stdout.rfind(b"\n")
    if nl == -1:
        if allow_404:
            return None
        raise RuntimeError(f"Malformed curl output for {url}")
    body = stdout[:nl]
    code = int(stdout[nl + 1 :].decode("ascii", "replace").strip() or "0")

    if code == 404:
        if allow_404:
            _write_bytes_atomic(miss_path, b"404")
            return None
        raise RuntimeError(f"HTTP 404 for {url}")
    if code != 200:
        if allow_404:
            return None
        raise RuntimeError(f"HTTP {code} for {url}")

    _write_bytes_atomic(cache_path, body)
    return body


def fetch_json(url: str, cache_dir: Path) -> dict:
    raw = curl_cached(url, cache_dir, ext=".json", allow_404=False)
    assert raw is not None
    return json.loads(raw.decode("utf-8"))


def parse_evolution_chain(chain_node: dict, out: dict[int, list[dict]]) -> None:
    src_id = extract_id_from_url(chain_node.get("species", {}).get("url"))
    children = chain_node.get("evolves_to", []) or []
    if src_id is not None and 1 <= src_id <= 1025 and children:
        rules = []
        for child in children:
            to_id = extract_id_from_url(child.get("species", {}).get("url"))
            if to_id is None or not (1 <= to_id <= 1025):
                continue
            details = child.get("evolution_details", []) or []
            trade_held_key = None
            for d in details:
                if (d.get("trigger") or {}).get("name") == "trade":
                    raw_held = (d.get("held_item") or {}).get("name")
                    if raw_held:
                        slug = raw_held.strip().lower().replace("-", "_")
                        if slug in TRADE_HELD_ITEM_MAP:
                            trade_held_key = TRADE_HELD_ITEM_MAP[slug]
                            break
            detail = details[0] if details else {}
            trig = (detail.get("trigger") or {}).get("name", "level-up")
            if trade_held_key is not None:
                rule = {"to": to_id, "trigger": "item", "item": trade_held_key}
            elif trig == "trade":
                rule = {"to": to_id, "trigger": "link_cable", "item": "link_cable"}
            elif trig == "use-item":
                raw_item = (detail.get("item") or {}).get("name", "prism-stone")
                rule = {"to": to_id, "trigger": "item", "item": normalize_evo_item(raw_item)}
            else:
                min_lvl = detail.get("min_level")
                held_item = (detail.get("held_item") or {}).get("name")
                time_of_day = detail.get("time_of_day") or ""
                min_hap = detail.get("min_happiness") or detail.get("min_affection")
                if min_lvl is not None:
                    rule = {"to": to_id, "trigger": "level", "level": min(100, max(1, int(min_lvl)))}
                elif held_item:
                    if time_of_day == "night":
                        rule = {"to": to_id, "trigger": "item", "item": "moon_stone"}
                    elif time_of_day == "day":
                        rule = {"to": to_id, "trigger": "item", "item": "sun_stone"}
                    else:
                        rule = {"to": to_id, "trigger": "item", "item": "prism_stone"}
                elif min_hap is not None:
                    # Baby Pokemon evolve around Lv 16; other friendship evos around Lv 24
                    is_baby = bool(chain_node.get("is_baby"))
                    rule = {"to": to_id, "trigger": "level", "level": 16 if is_baby else 24}
                else:
                    # Move-known / biome / special level-up triggers
                    rule = {"to": to_id, "trigger": "level", "level": 32}
            rules.append(rule)
        if rules:
            out[src_id] = rules

    for child in children:
        parse_evolution_chain(child, out)


def decode_png_rgba_stdlib(raw: bytes) -> tuple[int, int, list[tuple[int, int, int, int]]]:
    """Pure-Python stdlib PNG -> RGBA decoder supporting color types 0, 2, 3 (PLTE+tRNS), 4, 6."""
    if not raw.startswith(b"\x89PNG\r\n\x1a\n"):
        raise ValueError("Not a PNG")
    pos = 8
    w = h = bit_depth = color_type = interlace = 0
    plte: list[tuple[int, int, int]] = []
    trns: bytes = b""
    idat = bytearray()

    while pos + 8 <= len(raw):
        length = struct.unpack(">I", raw[pos : pos + 4])[0]
        ctype = raw[pos + 4 : pos + 8]
        data = raw[pos + 8 : pos + 8 + length]
        pos += 12 + length
        if ctype == b"IHDR":
            w, h, bit_depth, color_type, _comp, _filt, interlace = struct.unpack(">IIBBBBB", data)
        elif ctype == b"PLTE":
            plte = [(data[i], data[i + 1], data[i + 2]) for i in range(0, len(data), 3)]
        elif ctype == b"tRNS":
            trns = data
        elif ctype == b"IDAT":
            idat.extend(data)
        elif ctype == b"IEND":
            break

    if interlace != 0:
        raise ValueError("Interlaced PNG unsupported in stdlib decoder")

    decompressed = zlib.decompress(bytes(idat))
    channels_map = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}
    ch = channels_map[color_type]
    bits_per_pixel = ch * bit_depth
    bpp = max(1, (bits_per_pixel + 7) // 8)
    stride = (w * bits_per_pixel + 7) // 8

    def paeth(a: int, b: int, c: int) -> int:
        p = a + b - c
        pa = abs(p - a)
        pb = abs(p - b)
        pc = abs(p - c)
        if pa <= pb and pa <= pc:
            return a
        return b if pb <= pc else c

    rows: list[bytes] = []
    prev = bytes(stride)
    idx = 0
    for _ in range(h):
        ftype = decompressed[idx]
        idx += 1
        scan = bytearray(decompressed[idx : idx + stride])
        idx += stride
        if ftype == 1:
            for i in range(bpp, stride):
                scan[i] = (scan[i] + scan[i - bpp]) & 0xFF
        elif ftype == 2:
            for i in range(stride):
                scan[i] = (scan[i] + prev[i]) & 0xFF
        elif ftype == 3:
            for i in range(stride):
                left = scan[i - bpp] if i >= bpp else 0
                scan[i] = (scan[i] + ((left + prev[i]) >> 1)) & 0xFF
        elif ftype == 4:
            for i in range(stride):
                left = scan[i - bpp] if i >= bpp else 0
                up = prev[i]
                up_left = prev[i - bpp] if i >= bpp else 0
                scan[i] = (scan[i] + paeth(left, up, up_left)) & 0xFF
        elif ftype != 0:
            raise ValueError(f"Unsupported PNG filter {ftype}")
        prev = bytes(scan)
        rows.append(prev)

    pixels: list[tuple[int, int, int, int]] = []
    if color_type == 3:
        # Indexed palette (1, 2, 4, or 8 bit)
        mask = (1 << bit_depth) - 1
        per_byte = 8 // bit_depth
        for row in rows:
            px_out = 0
            for byte in row:
                for shift in range(per_byte - 1, -1, -1):
                    if px_out >= w:
                        break
                    pi = (byte >> (shift * bit_depth)) & mask
                    r, g, b = plte[pi] if pi < len(plte) else (0, 0, 0)
                    a = trns[pi] if pi < len(trns) else 255
                    pixels.append((r, g, b, a))
                    px_out += 1
    elif color_type == 6 and bit_depth == 8:
        for row in rows:
            for i in range(0, w * 4, 4):
                pixels.append((row[i], row[i + 1], row[i + 2], row[i + 3]))
    elif color_type == 6 and bit_depth == 16:
        for row in rows:
            for i in range(0, w * 8, 8):
                pixels.append((row[i], row[i + 2], row[i + 4], row[i + 6]))
    elif color_type == 2 and bit_depth == 8:
        tr_rgb = struct.unpack(">HHH", trns[:6]) if len(trns) >= 6 else None
        for row in rows:
            for i in range(0, w * 3, 3):
                r, g, b = row[i], row[i + 1], row[i + 2]
                a = 0 if (tr_rgb is not None and (r, g, b) == tr_rgb) else 255
                pixels.append((r, g, b, a))
    elif color_type == 4 and bit_depth == 8:
        for row in rows:
            for i in range(0, w * 2, 2):
                v, a = row[i], row[i + 1]
                pixels.append((v, v, v, a))
    elif color_type == 0 and bit_depth == 8:
        tr_g = struct.unpack(">H", trns[:2])[0] if len(trns) >= 2 else None
        for row in rows:
            for i in range(w):
                v = row[i]
                a = 0 if (tr_g is not None and v == tr_g) else 255
                pixels.append((v, v, v, a))
    else:
        raise ValueError(f"Unsupported PNG color_type={color_type} bit_depth={bit_depth}")

    return w, h, pixels


def process_png_bytes(raw: bytes, max_w: int = 96, max_h: int = 96):
    """Trim transparent margins while preserving native pixel art resolution."""
    if Image is not None:
        img = Image.open(io.BytesIO(raw)).convert("RGBA")
        w, h = img.size
        pixels = list(img.get_flattened_data() if hasattr(img, "get_flattened_data") else img.getdata())
    else:
        w, h, pixels = decode_png_rgba_stdlib(raw)

    # Crop to opaque (alpha >= 128) bounding box
    min_x, min_y, max_x, max_y = w, h, -1, -1
    for y in range(h):
        row_off = y * w
        for x in range(w):
            if pixels[row_off + x][3] >= 128:
                if x < min_x:
                    min_x = x
                if x > max_x:
                    max_x = x
                if y < min_y:
                    min_y = y
                if y > max_y:
                    max_y = y
    if min_x <= max_x and min_y <= max_y:
        cw = max_x - min_x + 1
        ch = max_y - min_y + 1
        cropped = []
        for y in range(min_y, max_y + 1):
            row_off = y * w
            cropped.extend(pixels[row_off + min_x : row_off + max_x + 1])
        w, h, pixels = cw, ch, cropped

    # Nearest-neighbor downscale if larger than max_w x max_h
    if w > max_w or h > max_h:
        scale = min(max_w / w, max_h / h)
        nw = max(1, int(round(w * scale)))
        nh = max(1, int(round(h * scale)))
        resized = []
        for ny in range(nh):
            sy = min(h - 1, int(ny * h / nh))
            row_off = sy * w
            for nx in range(nw):
                sx = min(w - 1, int(nx * w / nw))
                resized.append(pixels[row_off + sx])
        w, h, pixels = nw, nh, resized

    opaque_counts: dict[tuple[int, int, int], int] = {}
    for r, g, b, a in pixels:
        if a >= 128:
            rgb = (r, g, b)
            opaque_counts[rgb] = opaque_counts.get(rgb, 0) + 1

    if len(opaque_counts) <= 255:
        palette = list(opaque_counts.keys())
        color_to_idx = {rgb: idx + 1 for idx, rgb in enumerate(palette)}
        indexed = bytearray(w * h)
        for i, (r, g, b, a) in enumerate(pixels):
            indexed[i] = 0 if a < 128 else color_to_idx[(r, g, b)]
    else:
        # Keep top 255 most frequent colors (or quantized RGB buckets) and map remaining to nearest
        top_colors = [rgb for rgb, _ in sorted(opaque_counts.items(), key=lambda kv: -kv[1])[:255]]
        palette = top_colors
        color_to_idx = {rgb: idx + 1 for idx, rgb in enumerate(palette)}
        nearest_cache: dict[tuple[int, int, int], int] = {}
        indexed = bytearray(w * h)
        for i, (r, g, b, a) in enumerate(pixels):
            if a < 128:
                indexed[i] = 0
                continue
            rgb = (r, g, b)
            idx = color_to_idx.get(rgb)
            if idx is None:
                idx = nearest_cache.get(rgb)
                if idx is None:
                    best_i = 0
                    best_d = 10**9
                    for pi, (pr, pg, pb) in enumerate(palette):
                        d = (r - pr) ** 2 + (g - pg) ** 2 + (b - pb) ** 2
                        if d < best_d:
                            best_d = d
                            best_i = pi
                    idx = best_i + 1
                    nearest_cache[rgb] = idx
            indexed[i] = idx

    return w, h, palette, bytes(indexed)


def sprite_urls_for(pid: int, slug: str, shiny: bool) -> list[str]:
    sub = "shiny/" if shiny else ""
    if pid <= 649:
        return [
            f"https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/pokemon/{sub}{pid}.png",
            f"https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/pokemon/{sub}{pid}.png",
        ]
    sd_dir = "gen5-shiny" if shiny else "gen5"
    return [
        f"https://play.pokemonshowdown.com/sprites/{sd_dir}/{slug}.png",
        f"https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/pokemon/{sub}{pid}.png",
        f"https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/pokemon/{sub}{pid}.png",
        f"https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/pokemon/other/home/{sub}{pid}.png",
        f"https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/pokemon/other/official-artwork/{sub}{pid}.png",
    ]


def fetch_one_sprite(pid: int, slug: str, shiny: bool, cache_dir: Path):
    urls = sprite_urls_for(pid, slug, shiny)
    for idx, url in enumerate(urls):
        raw = curl_cached(url, cache_dir, ext=".png", allow_404=True)
        if raw:
            try:
                w, h, palette, indexed = process_png_bytes(raw)
                if w > 0 and h > 0 and len(palette) > 0:
                    source = "showdown" if "pokemonshowdown.com" in url else ("pokeapi" if idx <= 2 else "fallback")
                    return pid, shiny, w, h, palette, indexed, source
            except Exception:
                continue
    raise RuntimeError(f"Failed to fetch sprite for #{pid} ({slug}, shiny={shiny}) from any source")


def fetch_one_metadata(pid: int, cache_dir: Path):
    poke_json = fetch_json(f"https://pokeapi.co/api/v2/pokemon/{pid}", cache_dir)
    sp_json = fetch_json(f"https://pokeapi.co/api/v2/pokemon-species/{pid}", cache_dir)
    return pid, poke_json, sp_json


def fetch_one_item_sprite(item_id: int, shop_key: str, api_slug: str, cache_dir: Path):
    urls = [
        f"https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/items/{api_slug}.png",
        f"https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/items/{api_slug}.png",
    ]
    for url in urls:
        raw = curl_cached(url, cache_dir, ext=".png", allow_404=True)
        if raw:
            try:
                w, h, palette, indexed = process_png_bytes(raw, max_w=48, max_h=48)
                if w > 0 and h > 0 and len(palette) > 0:
                    return item_id, shop_key, w, h, palette, indexed
            except Exception:
                continue
    raise RuntimeError(f"Failed to fetch official item sprite for {shop_key} ({api_slug})")


def build_items_sprites_bin(cache_dir: Path) -> int:
    print(f"==> Packing {len(SHOP_ITEM_SPRITES)} official PokéAPI item sprites...")
    entries = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=12) as pool:
        futs = [
            pool.submit(fetch_one_item_sprite, iid, key, slug, cache_dir)
            for iid, key, slug in SHOP_ITEM_SPRITES
        ]
        for fut in concurrent.futures.as_completed(futs):
            entries.append(fut.result())
    entries.sort(key=lambda r: r[0])
    assert len(entries) == len(SHOP_ITEM_SPRITES)

    raw_stream = bytearray()
    for item_id, _key, w, h, palette, indexed in entries:
        raw_stream.extend(struct.pack("<HBBBB", item_id, 0, w, h, len(palette)))
        for r, g, b in palette:
            raw_stream.extend(bytes((r, g, b)))
        raw_stream.extend(indexed)

    compressed = zlib.compress(bytes(raw_stream), level=9)
    header = b"PKSP" + struct.pack("<BH", 1, len(entries))
    out_path = ASSETS_DIR / "items_sprites.bin"
    out_path.write_bytes(header + compressed)
    packed_sz = out_path.stat().st_size
    print(
        f"  wrote {out_path.name:<22} ({len(entries):2d} items, raw={len(raw_stream)/1024:5.1f} KB, "
        f"packed={packed_sz/1024:4.1f} KB)"
    )
    return packed_sz


def fetch_one_type_badge(type_id: int, type_key: str, cache_dir: Path):
    urls = [
        f"https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/types/generation-ix/scarlet-violet/{type_id}.png",
        f"https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/types/generation-ix/scarlet-violet/{type_id}.png",
    ]
    for url in urls:
        raw = curl_cached(url, cache_dir, ext=".png", allow_404=True)
        if raw and raw.startswith(b"\x89PNG\r\n\x1a\n") and len(raw) >= 24:
            w, h = struct.unpack(">II", raw[16:24])
            if w > 0 and h > 0:
                return type_id, type_key, w, h, raw
    raise RuntimeError(
        f"Failed to fetch official Scarlet & Violet type badge for {type_key} (type_id={type_id})"
    )


def build_type_badges_pngs(cache_dir: Path) -> int:
    print(f"==> Fetching {len(POKEMON_TYPE_BADGES)} official Gen IX Scarlet & Violet type badge PNGs...")
    types_dir = ASSETS_DIR / "types"
    types_dir.mkdir(parents=True, exist_ok=True)
    entries = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=12) as pool:
        futs = [
            pool.submit(fetch_one_type_badge, tid, key, cache_dir)
            for tid, key in POKEMON_TYPE_BADGES
        ]
        for fut in concurrent.futures.as_completed(futs):
            entries.append(fut.result())
    entries.sort(key=lambda r: r[0])
    assert len(entries) == len(POKEMON_TYPE_BADGES)

    total_bytes = 0
    dims = set()
    for _tid, key, w, h, raw in entries:
        out_path = types_dir / f"{key}.png"
        out_path.write_bytes(raw)
        total_bytes += len(raw)
        dims.add((w, h))
    print(
        f"  wrote assets/types/*.png ({len(entries):2d} badges, dims={sorted(dims)}, "
        f"total={total_bytes/1024:.1f} KB)"
    )
    return total_bytes


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--skip-sprites", action="store_true")
    parser.add_argument("--items-only", action="store_true")
    parser.add_argument("--types-only", action="store_true")
    parser.add_argument("--cache-dir", default=str(Path.home() / ".cache" / "poke_all_assets_cache"))
    parser.add_argument("--workers", type=int, default=16)
    args = parser.parse_args()

    cache_dir = Path(args.cache_dir)
    cache_dir.mkdir(parents=True, exist_ok=True)
    if os.name == "posix":
        os.chmod(cache_dir, 0o700)
    ASSETS_DIR.mkdir(parents=True, exist_ok=True)

    if args.items_only:
        build_items_sprites_bin(cache_dir)
        return
    if args.types_only:
        build_type_badges_pngs(cache_dir)
        return

    print("==> Phase 1: Fetching PokeAPI metadata for #0001-#1025...")
    poke_by_id: dict[int, dict] = {}
    sp_by_id: dict[int, dict] = {}
    chain_urls: set[str] = set()

    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as pool:
        futs = [pool.submit(fetch_one_metadata, pid, cache_dir) for pid in range(1, 1026)]
        done = 0
        for fut in concurrent.futures.as_completed(futs):
            pid, p_json, s_json = fut.result()
            poke_by_id[pid] = p_json
            sp_by_id[pid] = s_json
            c_url = (s_json.get("evolution_chain") or {}).get("url")
            if c_url:
                chain_urls.add(c_url)
            done += 1
            if done % 150 == 0 or done == 1025:
                print(f"  metadata {done}/1025...")

    print(f"==> Phase 2: Fetching {len(chain_urls)} unique evolution chains...")
    evolutions_by_id: dict[int, list[dict]] = {}
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as pool:
        futs = [pool.submit(fetch_json, url, cache_dir) for url in sorted(chain_urls)]
        for fut in concurrent.futures.as_completed(futs):
            c_json = fut.result()
            chain = c_json.get("chain")
            if chain:
                parse_evolution_chain(chain, evolutions_by_id)

    # Apply explicit branched & special cross-gen evolution overrides
    for src_id, override_rules in EVOLUTION_OVERRIDES.items():
        evolutions_by_id[src_id] = override_rules

    # Compute evolves_from map from canonical evolutions_by_id
    evolves_from_map: dict[int, int] = {}
    for src_id, rules in evolutions_by_id.items():
        for rule in rules:
            evolves_from_map.setdefault(rule["to"], src_id)

    # Build all 1,025 species entries grouped by generation
    by_gen: dict[int, list[dict]] = {g[0]: [] for g in GENERATIONS}
    slug_by_id: dict[int, str] = {}

    for pid in range(1, 1026):
        p_json = poke_by_id[pid]
        s_json = sp_by_id[pid]
        gen_num, region = gen_for_id(pid)
        name = clean_display_name(s_json, p_json.get("name", f"pokemon-{pid}"))
        slug = to_showdown_slug(name)
        slug_by_id[pid] = slug

        types = [
            t["type"]["name"].lower()
            for t in sorted(p_json.get("types", []), key=lambda x: x.get("slot", 0))
            if t.get("type", {}).get("name")
        ] or ["normal"]

        catch_rate = min(255, max(3, int(s_json.get("capture_rate") or 45)))
        is_legendary = bool(
            s_json.get("is_legendary")
            or s_json.get("is_mythical")
            or (pid in ULTRA_BEAST_IDS)
            or (pid in PARADOX_IDS)
        )

        api_pre_id = extract_id_from_url((s_json.get("evolves_from_species") or {}).get("url"))
        evolves_from = evolves_from_map.get(pid, api_pre_id)
        first_stage = (evolves_from is None) and (not is_legendary)

        flavor = clean_flavor_text(s_json, types[0].upper(), region)
        evos = evolutions_by_id.get(pid, [])

        entry = {
            "id": pid,
            "name": name,
            "slug": slug,
            "generation": gen_num,
            "types": types,
            "catch_rate": catch_rate,
            "first_stage": first_stage,
            "is_legendary": is_legendary,
            "evolutions": evos,
            "flavor": flavor,
        }
        if evolves_from is not None:
            entry["evolves_from"] = evolves_from

        by_gen[gen_num].append(entry)

    # Validate metadata invariants across all 1,025 species
    all_entries = [e for g in GENERATIONS for e in by_gen[g[0]]]
    assert len(all_entries) == 1025, f"Expected 1025 species, got {len(all_entries)}"
    all_ids = {e["id"] for e in all_entries}
    assert all_ids == set(range(1, 1026)), "Missing or duplicate species IDs"

    for e in all_entries:
        if e["is_legendary"]:
            assert not e["first_stage"], f"Legendary/Special #{e['id']} {e['name']} must not be first_stage"
        for rule in e["evolutions"]:
            assert rule["to"] in all_ids, f"Invalid evolution target {rule['to']} from #{e['id']}"
            if rule["trigger"] in ("item", "link_cable"):
                assert rule.get("item") in VALID_SHOP_EVO_ITEMS, (
                    f"Invalid evolution item {rule.get('item')} on #{e['id']} -> #{rule['to']}"
                )

    total_json_bytes = 0
    total_starters = 0
    for gen_num, region, start_id, end_id in GENERATIONS:
        entries = by_gen[gen_num]
        expected_len = end_id - start_id + 1
        assert len(entries) == expected_len, f"Gen {gen_num} expected {expected_len}, got {len(entries)}"
        out_path = ASSETS_DIR / f"gen{gen_num}_pokedex.json"
        raw_json = json.dumps(entries, separators=(",", ":"), ensure_ascii=True).encode("utf-8")
        out_path.write_bytes(raw_json)
        total_json_bytes += len(raw_json)
        gen_starters = sum(1 for e in entries if e["first_stage"])
        total_starters += gen_starters
        print(
            f"  wrote {out_path.name:<22} ({len(entries):3d} species, {gen_starters:2d} base starters, "
            f"{len(raw_json)/1024:5.1f} KB)"
        )
    print(f"Total metadata JSON: {total_json_bytes/1024:.1f} KB ({total_starters} base starters across 9 gens)")

    if args.skip_sprites:
        return

    print("==> Phase 3: Downloading & packing 2,050 static 2D pixel sprites (normal + shiny)...")
    tasks = [(pid, slug_by_id[pid], shiny) for pid in range(1, 1026) for shiny in (False, True)]
    by_gen_sprites: dict[int, list] = {g[0]: [] for g in GENERATIONS}
    source_counts = {"showdown": 0, "pokeapi": 0, "fallback": 0}

    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as pool:
        futs = [pool.submit(fetch_one_sprite, pid, slug, shiny, cache_dir) for pid, slug, shiny in tasks]
        done = 0
        for fut in concurrent.futures.as_completed(futs):
            pid, shiny, w, h, palette, indexed, src = fut.result()
            gen_num, _ = gen_for_id(pid)
            by_gen_sprites[gen_num].append((pid, shiny, w, h, palette, indexed))
            source_counts[src] = source_counts.get(src, 0) + 1
            done += 1
            if done % 250 == 0 or done == len(tasks):
                print(f"  packed {done}/{len(tasks)} sprites...")

    print(f"  sprite sources: {source_counts}")

    # The renderer supplies a palette fallback for these reviewed Gen 9 source duplicates.
    reviewed_duplicates = {922, 933, 940, 949, 953, 954, 981}
    for group in by_gen_sprites.values():
        colors = {}
        for pid, shiny, w, h, palette, indexed in group:
            rendered = (w, h, tuple(palette[i - 1] if i else None for i in indexed))
            if colors.get(pid) == rendered:
                if pid not in reviewed_duplicates:
                    raise ValueError(f"Identical rendered normal/shiny pair #{pid}")
                print(f"  WARNING: #{pid} has identical colors. Using reviewed offline palette.")
            colors[pid] = rendered

    total_bin_bytes = 0
    total_raw_bytes = 0
    for gen_num, region, start_id, end_id in GENERATIONS:
        entries = by_gen_sprites[gen_num]
        entries.sort(key=lambda r: (r[0], 1 if r[1] else 0))
        expected_sprites = (end_id - start_id + 1) * 2
        assert len(entries) == expected_sprites, f"Gen {gen_num} expected {expected_sprites} sprites, got {len(entries)}"

        raw_stream = bytearray()
        for pid, shiny, w, h, palette, indexed in entries:
            variant = 1 if shiny else 0
            raw_stream.extend(struct.pack("<HBBBB", pid, variant, w, h, len(palette)))
            for r, g, b in palette:
                raw_stream.extend(bytes((r, g, b)))
            raw_stream.extend(indexed)

        compressed = zlib.compress(bytes(raw_stream), level=9)
        header = b"PKSP" + struct.pack("<BH", 1, len(entries))
        out_path = ASSETS_DIR / f"gen{gen_num}_sprites.bin"
        out_path.write_bytes(header + compressed)

        packed_sz = out_path.stat().st_size
        total_bin_bytes += packed_sz
        total_raw_bytes += len(raw_stream)
        print(
            f"  wrote {out_path.name:<22} ({len(entries):3d} sprites, raw={len(raw_stream)/1024:6.1f} KB, "
            f"packed={packed_sz/1024:5.1f} KB)"
        )

    items_bin_bytes = build_items_sprites_bin(cache_dir)
    types_png_bytes = build_type_badges_pngs(cache_dir)
    print(
        f"Total sprites PKSP: raw={total_raw_bytes/1024/1024:.2f} MB, "
        f"packed={total_bin_bytes/1024:.1f} KB ({total_bin_bytes/1024/1024:.2f} MB) "
        f"+ items={items_bin_bytes/1024:.1f} KB + types={types_png_bytes/1024:.1f} KB"
    )
    print(
        f"GRAND TOTAL bundled assets (JSON + PKSP + types): "
        f"{(total_json_bytes + total_bin_bytes + items_bin_bytes + types_png_bytes)/1024:.1f} KB "
        f"({(total_json_bytes + total_bin_bytes + items_bin_bytes + types_png_bytes)/1024/1024:.2f} MB)"
    )


if __name__ == "__main__":
    main()
