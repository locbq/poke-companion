#!/usr/bin/env python3
"""
Builds the offline Gen 1 (151 Pokemon) assets for poke-cli-wrapper:
  - assets/gen1_pokedex.json  (canonical metadata, types, catch rates, evolutions)
  - assets/gen1_sprites.bin   (compact PKSP v1 zlib-compressed pixel art for 151 normal + 151 shiny)

Usage:
  python3 scripts/build_gen1_assets.py [--skip-sprites]
"""

import argparse
import concurrent.futures
import io
import json
import os
import struct
import subprocess
import sys
import urllib.request
import zlib
from pathlib import Path
from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
ASSETS_DIR = ROOT / "assets"

# Canonical Gen 1 (151) species table:
# (id, name, [types], catch_rate, is_legendary, flavor)
GEN1_SPECIES = [
    (1, "Bulbasaur", ["grass", "poison"], 45, False, "A strange seed was planted on its back at birth."),
    (2, "Ivysaur", ["grass", "poison"], 45, False, "When the bulb on its back grows large, it blooms."),
    (3, "Venusaur", ["grass", "poison"], 45, False, "Its plant blooms when it is absorbing solar energy."),
    (4, "Charmander", ["fire"], 45, False, "The flame on its tail indicates its life force."),
    (5, "Charmeleon", ["fire"], 45, False, "When it swings its burning tail, it raises the heat."),
    (6, "Charizard", ["fire", "flying"], 45, False, "Spits fire that is hot enough to melt boulders."),
    (7, "Squirtle", ["water"], 45, False, "Shoots water at prey while hiding in its shell."),
    (8, "Wartortle", ["water"], 45, False, "Often hides in water to stalk unwary prey."),
    (9, "Blastoise", ["water"], 45, False, "A brutal Pokemon with pressurized water jets."),
    (10, "Caterpie", ["bug"], 255, False, "Its short feet are tipped with suction pads."),
    (11, "Metapod", ["bug"], 120, False, "This Pokemon is vulnerable while its shell is soft."),
    (12, "Butterfree", ["bug", "flying"], 45, False, "In battle, it flaps its wings at high speed."),
    (13, "Weedle", ["bug", "poison"], 255, False, "Often found in forests, eating leaves."),
    (14, "Kakuna", ["bug", "poison"], 120, False, "Almost incapable of moving, it hardens its shell."),
    (15, "Beedrill", ["bug", "poison"], 45, False, "Flies at high speed and attacks with toxic stingers."),
    (16, "Pidgey", ["normal", "flying"], 255, False, "A common sight in forests and woods."),
    (17, "Pidgeotto", ["normal", "flying"], 120, False, "Very protective of its sprawling territorial area."),
    (18, "Pidgeot", ["normal", "flying"], 45, False, "When hunting, it skims the surface of water at Mach 2."),
    (19, "Rattata", ["normal"], 255, False, "Bites anything when it attacks; quick and scrappy."),
    (20, "Raticate", ["normal"], 127, False, "Uses its whiskers to maintain balance at high speed."),
    (21, "Spearow", ["normal", "flying"], 255, False, "Eats bugs in grassy areas; flaps its short wings rapidly."),
    (22, "Fearow", ["normal", "flying"], 90, False, "With its huge and magnificent wings, it soars all day."),
    (23, "Ekans", ["poison"], 255, False, "Moves silently and stealthily through tall grass."),
    (24, "Arbok", ["poison"], 90, False, "The frightening patterns on its belly intimidate foes."),
    (25, "Pikachu", ["electric"], 190, False, "Stores electricity in the pouches on its cheeks."),
    (26, "Raichu", ["electric"], 75, False, "Its long tail serves as a ground to protect itself."),
    (27, "Sandshrew", ["ground"], 255, False, "Burrows deep underground in arid locations."),
    (28, "Sandslash", ["ground"], 90, False, "Curls up into a spiny ball when threatened."),
    (29, "Nidoran-F", ["poison"], 235, False, "Although small, its venomous barbs make it dangerous."),
    (30, "Nidorina", ["poison"], 120, False, "The female's horn develops slowly; prefers physical attacks."),
    (31, "Nidoqueen", ["poison", "ground"], 45, False, "Its hard scales provide strong protection in battle."),
    (32, "Nidoran-M", ["poison"], 235, False, "Stiffens its ears to sense danger from afar."),
    (33, "Nidorino", ["poison"], 120, False, "An aggressive Pokemon quick to attack with its horn."),
    (34, "Nidoking", ["poison", "ground"], 45, False, "Uses its powerful tail in battle to smash foes."),
    (35, "Clefairy", ["fairy"], 150, False, "Its magical and cute appeal has many admirers."),
    (36, "Clefable", ["fairy"], 25, False, "A timid fairy Pokemon rarely seen by people."),
    (37, "Vulpix", ["fire"], 190, False, "At the time of birth, it has just one white tail."),
    (38, "Ninetales", ["fire"], 75, False, "Very smart and vengeful; its nine tails hold mystic power."),
    (39, "Jigglypuff", ["normal", "fairy"], 170, False, "When its huge eyes light up, it sings a soothing lullaby."),
    (40, "Wigglytuff", ["normal", "fairy"], 50, False, "The body is soft and rubbery; inflates when angry."),
    (41, "Zubat", ["poison", "flying"], 255, False, "Forms colonies in perpetually dark places using sonar."),
    (42, "Golbat", ["poison", "flying"], 90, False, "Once it strikes, it will not stop draining energy."),
    (43, "Oddish", ["grass", "poison"], 255, False, "During the day, it keeps its face buried in the ground."),
    (44, "Gloom", ["grass", "poison"], 120, False, "The fluid oozing from its mouth is actually nectar."),
    (45, "Vileplume", ["grass", "poison"], 45, False, "The larger its petals, the more toxic pollen it carries."),
    (46, "Paras", ["bug", "grass"], 190, False, "Burrows to suck tree roots; mushrooms grow on its back."),
    (47, "Parasect", ["bug", "grass"], 75, False, "A host-parasite pair in which the mushroom has taken over."),
    (48, "Venonat", ["bug", "poison"], 190, False, "Lives in the shadows of tall trees; radar-like eyes."),
    (49, "Venomoth", ["bug", "poison"], 75, False, "The dust-like scales covering its wings scatter spores."),
    (50, "Diglett", ["ground"], 255, False, "Lives about one yard underground, feeding on roots."),
    (51, "Dugtrio", ["ground"], 50, False, "A team of Diglett triplets that triggers earthquakes."),
    (52, "Meowth", ["normal"], 255, False, "Adores circular objects and wanders streets for coins."),
    (53, "Persian", ["normal"], 90, False, "Although its fur has many admirers, it is tough to tame."),
    (54, "Psyduck", ["water"], 190, False, "While lulling foes with its vacant look, headaches build power."),
    (55, "Golduck", ["water"], 75, False, "Often seen swimming elegantly by lake shores at dusk."),
    (56, "Mankey", ["fighting"], 190, False, "Extremely quick to anger; docile one moment, thrashing next."),
    (57, "Primeape", ["fighting"], 75, False, "Always furious and tenacious to boot."),
    (58, "Growlithe", ["fire"], 190, False, "Very protective of its territory and fiercely loyal."),
    (59, "Arcanine", ["fire"], 75, False, "A Pokemon admired since the past for its blazing speed."),
    (60, "Poliwag", ["water"], 255, False, "Its newly grown legs prevent it from running well."),
    (61, "Poliwhirl", ["water"], 120, False, "Capable of living in or out of water with a hypnotic swirl."),
    (62, "Poliwrath", ["water", "fighting"], 45, False, "An adept swimmer at both the front crawl and breaststroke."),
    (63, "Abra", ["psychic"], 200, False, "Sleeps 18 hours a day and teleports at the first sign of danger."),
    (64, "Kadabra", ["psychic"], 100, False, "Emits special alpha waves from its body that bend spoons."),
    (65, "Alakazam", ["psychic"], 50, False, "Its brain can outperform a supercomputer; IQ of 5,000."),
    (66, "Machop", ["fighting"], 180, False, "Loves to build its muscles; trains in all martial arts."),
    (67, "Machoke", ["fighting"], 90, False, "Its muscular body is so powerful it wears a power-save belt."),
    (68, "Machamp", ["fighting"], 45, False, "Using its heavy muscles, it throws four-armed punches."),
    (69, "Bellsprout", ["grass", "poison"], 255, False, "A carnivorous Pokemon that traps and eats bugs."),
    (70, "Weepinbell", ["grass", "poison"], 120, False, "It spits out poison powder to immobilize the enemy."),
    (71, "Victreebel", ["grass", "poison"], 45, False, "Lives in huge colonies deep in jungles."),
    (72, "Tentacool", ["water", "poison"], 190, False, "Drifts in shallow seas; fires beams from crystal eyes."),
    (73, "Tentacruel", ["water", "poison"], 60, False, "Its 80 tentacles extend freely to ensnare prey."),
    (74, "Geodude", ["rock", "ground"], 255, False, "Found in fields and mountains; often mistaken for rocks."),
    (75, "Graveler", ["rock", "ground"], 120, False, "Rolls down slopes to move over any obstacle."),
    (76, "Golem", ["rock", "ground"], 45, False, "Its boulder-like body is extremely hard."),
    (77, "Ponyta", ["fire"], 190, False, "Its hooves are ten times harder than diamonds."),
    (78, "Rapidash", ["fire"], 60, False, "Very competitive, it chases anything that moves fast."),
    (79, "Slowpoke", ["water", "psychic"], 190, False, "Incredibly slow and dopey; takes five seconds to feel pain."),
    (80, "Slowbro", ["water", "psychic"], 75, False, "The Shellder latched onto its tail grants sharp focus."),
    (81, "Magnemite", ["electric", "steel"], 190, False, "Uses anti-gravity to stay suspended in midair."),
    (82, "Magneton", ["electric", "steel"], 60, False, "Formed by several Magnemite linked together."),
    (83, "Farfetch'd", ["normal", "flying"], 45, False, "The sprig of green onions it holds is its weapon."),
    (84, "Doduo", ["normal", "flying"], 190, False, "A bird that makes up for poor flying with blistering speed."),
    (85, "Dodrio", ["normal", "flying"], 45, False, "Uses its three brains to execute complex plans."),
    (86, "Seel", ["water"], 190, False, "The protruding horn on its head breaks through thick ice."),
    (87, "Dewgong", ["water", "ice"], 75, False, "Stores thermal energy in its body and swims in frigid seas."),
    (88, "Grimer", ["poison"], 190, False, "Appears in filthy areas; thrives by sucking up sludge."),
    (89, "Muk", ["poison"], 75, False, "Thickly covered with a vile, toxic sludge."),
    (90, "Shellder", ["water"], 190, False, "Its hard shell repels any kind of attack."),
    (91, "Cloyster", ["water", "ice"], 60, False, "When attacked, it launches its horns in quick volleys."),
    (92, "Gastly", ["ghost", "poison"], 190, False, "Almost invisible, this gaseous Pokemon cloaks targets."),
    (93, "Haunter", ["ghost", "poison"], 90, False, "Because of its ability to slip through walls, it lurks unseen."),
    (94, "Gengar", ["ghost", "poison"], 45, False, "Under a full moon, it mimics shadows and laughs softly."),
    (95, "Onix", ["rock", "ground"], 45, False, "As it grows, the stone portions of its body harden like diamond."),
    (96, "Drowzee", ["psychic"], 190, False, "Puts enemies to sleep and feasts on their dreams."),
    (97, "Hypno", ["psychic"], 75, False, "When it locks eyes with an enemy, it swings its pendulum."),
    (98, "Krabby", ["water"], 225, False, "Its pincers are not only powerful weapons, they balance it."),
    (99, "Kingler", ["water"], 60, False, "Its large pincer has 10,000 horsepower crushing force."),
    (100, "Voltorb", ["electric"], 190, False, "Usually found in power plants; easily mistaken for a Poke Ball."),
    (101, "Electrode", ["electric"], 60, False, "Stores electric energy under very high pressure."),
    (102, "Exeggcute", ["grass", "psychic"], 90, False, "Often mistaken for eggs; these six seeds gather tightly."),
    (103, "Exeggutor", ["grass", "psychic"], 45, False, "Legend has it that on rare occasions one of its heads drops off."),
    (104, "Cubone", ["ground"], 190, False, "Because it never removes its skull helmet, none know its face."),
    (105, "Marowak", ["ground"], 75, False, "The bone it holds is its key weapon, thrown like a boomerang."),
    (106, "Hitmonlee", ["fighting"], 45, False, "When in a hurry, its legs lengthen progressively."),
    (107, "Hitmonchan", ["fighting"], 45, False, "While apparently doing nothing, it fires lightning-fast punches."),
    (108, "Lickitung", ["normal"], 45, False, "Its tongue can be extended like a chameleon's."),
    (109, "Koffing", ["poison"], 190, False, "Because it stores several kinds of toxic gases, it floats."),
    (110, "Weezing", ["poison"], 60, False, "Where two kinds of poison gases meet, two Koffing fuse."),
    (111, "Rhyhorn", ["ground", "rock"], 120, False, "Its massive bones are 1,000 times harder than human bones."),
    (112, "Rhydon", ["ground", "rock"], 60, False, "Protected by an armor-like hide, it can live in molten lava."),
    (113, "Chansey", ["normal"], 30, False, "A rare and elusive Pokemon said to bring happiness."),
    (114, "Tangela", ["grass"], 45, False, "Its whole body is swathed with wide vines."),
    (115, "Kangaskhan", ["normal"], 45, False, "Raises its young in its belly pouch and fiercely defends it."),
    (116, "Horsea", ["water"], 225, False, "Known to shoot down flying bugs with precision blasts of ink."),
    (117, "Seadra", ["water"], 75, False, "Capable of swimming backwards by rapidly flapping its fins."),
    (118, "Goldeen", ["water"], 225, False, "Its tail fin billows like an elegant ballroom dress."),
    (119, "Seaking", ["water"], 60, False, "In autumn, it swims powerfully up rivers and waterfalls."),
    (120, "Staryu", ["water"], 225, False, "An enigmatic Pokemon that effortlessly regenerates limbs."),
    (121, "Starmie", ["water", "psychic"], 60, False, "Its central core glows with the seven colors of the rainbow."),
    (122, "Mr. Mime", ["psychic", "fairy"], 45, False, "If interrupted while miming, it creates invisible walls."),
    (123, "Scyther", ["bug", "flying"], 45, False, "With ninja-like agility and speed, it creates afterimages."),
    (124, "Jynx", ["ice", "psychic"], 45, False, "Seductively wiggles its hips as it walks in rhythmic dance."),
    (125, "Electabuzz", ["electric"], 45, False, "Normally found near power plants, causing major blackouts."),
    (126, "Magmar", ["fire"], 45, False, "Its body always burns with an orange glow like molten magma."),
    (127, "Pinsir", ["bug"], 45, False, "If it fails to crush the victim in its pincers, it tosses it."),
    (128, "Tauros", ["normal"], 45, False, "When it targets an enemy, it charges furiously whipping its tails."),
    (129, "Magikarp", ["water"], 255, False, "Famous for being terribly weak, yet holds legendary potential."),
    (130, "Gyarados", ["water", "flying"], 45, False, "Rarely seen in the wild; huge and vicious when enraged."),
    (131, "Lapras", ["water", "ice"], 45, False, "A gentle Pokemon that loves ferrying people across the sea."),
    (132, "Ditto", ["normal"], 35, False, "Capable of copying an enemy's genetic code on sight."),
    (133, "Eevee", ["normal"], 45, False, "Its genetic code is irregular; it may evolve in many ways."),
    (134, "Vaporeon", ["water"], 45, False, "Lives close to water; its cells mirror water molecules."),
    (135, "Jolteon", ["electric"], 45, False, "Accumulates negative ions to blast 10,000-volt bolts."),
    (136, "Flareon", ["fire"], 45, False, "Stores thermal energy in an internal flame sac."),
    (137, "Porygon", ["normal"], 45, False, "A Pokemon made entirely of programming code."),
    (138, "Omanyte", ["rock", "water"], 45, False, "Although long extinct, it was resurrected from an ancient fossil."),
    (139, "Omastar", ["rock", "water"], 45, False, "A prehistoric Pokemon with a heavy, spiked spiral shell."),
    (140, "Kabuto", ["rock", "water"], 45, False, "A Pokemon resurrected from a fossil found on an ancient seabed."),
    (141, "Kabutops", ["rock", "water"], 45, False, "Its sleek shape is perfect for swimming and slicing prey."),
    (142, "Aerodactyl", ["rock", "flying"], 45, False, "A ferocious prehistoric Pokemon restored from amber DNA."),
    (143, "Snorlax", ["normal"], 25, False, "Very lazy; just eats and sleeps, growing steadily larger."),
    (144, "Articuno", ["ice", "flying"], 3, True, "A legendary bird Pokemon said to appear to doomed travelers in snow."),
    (145, "Zapdos", ["electric", "flying"], 3, True, "A legendary bird Pokemon said to appear from storm clouds."),
    (146, "Moltres", ["fire", "flying"], 3, True, "Known as the legendary bird of fire; every flap creates embers."),
    (147, "Dratini", ["dragon"], 45, False, "Long considered a mythical Pokemon until a colony was found."),
    (148, "Dragonair", ["dragon"], 45, False, "A mystical Pokemon that exudes a gentle aura and shifts weather."),
    (149, "Dragonite", ["dragon", "flying"], 45, False, "An extremely rarely seen marine Pokemon able to circle the globe."),
    (150, "Mewtwo", ["psychic"], 3, True, "Created by a scientist after years of horrific gene splicing."),
    (151, "Mew", ["psychic"], 45, True, "So rare it is still said to be a mirage; holds all Pokemon DNA."),
]

# Canonical Gen 1 evolution rules: from_id -> list of rules
GEN1_EVOLUTIONS = {
    1: [{"to": 2, "trigger": "level", "level": 16}],
    2: [{"to": 3, "trigger": "level", "level": 32}],
    4: [{"to": 5, "trigger": "level", "level": 16}],
    5: [{"to": 6, "trigger": "level", "level": 36}],
    7: [{"to": 8, "trigger": "level", "level": 16}],
    8: [{"to": 9, "trigger": "level", "level": 36}],
    10: [{"to": 11, "trigger": "level", "level": 7}],
    11: [{"to": 12, "trigger": "level", "level": 10}],
    13: [{"to": 14, "trigger": "level", "level": 7}],
    14: [{"to": 15, "trigger": "level", "level": 10}],
    16: [{"to": 17, "trigger": "level", "level": 18}],
    17: [{"to": 18, "trigger": "level", "level": 36}],
    19: [{"to": 20, "trigger": "level", "level": 20}],
    21: [{"to": 22, "trigger": "level", "level": 20}],
    23: [{"to": 24, "trigger": "level", "level": 22}],
    25: [{"to": 26, "trigger": "item", "item": "thunder_stone"}],
    27: [{"to": 28, "trigger": "level", "level": 22}],
    29: [{"to": 30, "trigger": "level", "level": 16}],
    30: [{"to": 31, "trigger": "item", "item": "moon_stone"}],
    32: [{"to": 33, "trigger": "level", "level": 16}],
    33: [{"to": 34, "trigger": "item", "item": "moon_stone"}],
    35: [{"to": 36, "trigger": "item", "item": "moon_stone"}],
    37: [{"to": 38, "trigger": "item", "item": "fire_stone"}],
    39: [{"to": 40, "trigger": "item", "item": "moon_stone"}],
    41: [{"to": 42, "trigger": "level", "level": 22}],
    43: [{"to": 44, "trigger": "level", "level": 21}],
    44: [{"to": 45, "trigger": "item", "item": "leaf_stone"}],
    46: [{"to": 47, "trigger": "level", "level": 24}],
    48: [{"to": 49, "trigger": "level", "level": 31}],
    50: [{"to": 51, "trigger": "level", "level": 26}],
    52: [{"to": 53, "trigger": "level", "level": 28}],
    54: [{"to": 55, "trigger": "level", "level": 33}],
    56: [{"to": 57, "trigger": "level", "level": 28}],
    58: [{"to": 59, "trigger": "item", "item": "fire_stone"}],
    60: [{"to": 61, "trigger": "level", "level": 25}],
    61: [{"to": 62, "trigger": "item", "item": "water_stone"}],
    63: [{"to": 64, "trigger": "level", "level": 16}],
    64: [{"to": 65, "trigger": "link_cable", "item": "link_cable"}],
    66: [{"to": 67, "trigger": "level", "level": 28}],
    67: [{"to": 68, "trigger": "link_cable", "item": "link_cable"}],
    69: [{"to": 70, "trigger": "level", "level": 21}],
    70: [{"to": 71, "trigger": "item", "item": "leaf_stone"}],
    72: [{"to": 73, "trigger": "level", "level": 30}],
    74: [{"to": 75, "trigger": "level", "level": 25}],
    75: [{"to": 76, "trigger": "link_cable", "item": "link_cable"}],
    77: [{"to": 78, "trigger": "level", "level": 40}],
    79: [{"to": 80, "trigger": "level", "level": 37}],
    81: [{"to": 82, "trigger": "level", "level": 30}],
    84: [{"to": 85, "trigger": "level", "level": 31}],
    86: [{"to": 87, "trigger": "level", "level": 34}],
    88: [{"to": 89, "trigger": "level", "level": 38}],
    90: [{"to": 91, "trigger": "item", "item": "water_stone"}],
    92: [{"to": 93, "trigger": "level", "level": 25}],
    93: [{"to": 94, "trigger": "link_cable", "item": "link_cable"}],
    96: [{"to": 97, "trigger": "level", "level": 26}],
    98: [{"to": 99, "trigger": "level", "level": 28}],
    100: [{"to": 101, "trigger": "level", "level": 30}],
    102: [{"to": 103, "trigger": "item", "item": "leaf_stone"}],
    104: [{"to": 105, "trigger": "level", "level": 28}],
    109: [{"to": 110, "trigger": "level", "level": 35}],
    111: [{"to": 112, "trigger": "level", "level": 42}],
    116: [{"to": 117, "trigger": "level", "level": 32}],
    118: [{"to": 119, "trigger": "level", "level": 33}],
    120: [{"to": 121, "trigger": "item", "item": "water_stone"}],
    129: [{"to": 130, "trigger": "level", "level": 20}],
    133: [
        {"to": 134, "trigger": "item", "item": "water_stone"},
        {"to": 135, "trigger": "item", "item": "thunder_stone"},
        {"to": 136, "trigger": "item", "item": "fire_stone"},
    ],
    138: [{"to": 139, "trigger": "level", "level": 40}],
    140: [{"to": 141, "trigger": "level", "level": 40}],
    147: [{"to": 148, "trigger": "level", "level": 30}],
    148: [{"to": 149, "trigger": "level", "level": 55}],
}


def build_pokedex_json() -> None:
    ASSETS_DIR.mkdir(parents=True, exist_ok=True)
    evolved_ids = set()
    for _src, rules in GEN1_EVOLUTIONS.items():
        for rule in rules:
            evolved_ids.add(rule["to"])

    entries = []
    for pid, name, types, catch_rate, is_legendary, flavor in GEN1_SPECIES:
        first_stage = (pid not in evolved_ids) and (not is_legendary)
        entries.append({
            "id": pid,
            "name": name,
            "generation": 1,
            "types": types,
            "catch_rate": catch_rate,
            "first_stage": first_stage,
            "is_legendary": is_legendary,
            "evolutions": GEN1_EVOLUTIONS.get(pid, []),
            "flavor": flavor,
        })

    assert len(entries) == 151, f"Expected 151 Gen 1 entries, got {len(entries)}"
    ids = {e["id"] for e in entries}
    for e in entries:
        for rule in e["evolutions"]:
            assert rule["to"] in ids, f"Invalid evolution target {rule['to']}"

    out_path = ASSETS_DIR / "gen1_pokedex.json"
    with open(out_path, "w", encoding="utf-8") as f:
        json.dump(entries, f, indent=2)
    first_count = sum(1 for e in entries if e["first_stage"])
    print(f"Wrote {out_path} ({len(entries)} species, {first_count} selectable first-stage starters)")


def process_png_bytes(raw: bytes, max_w: int = 96, max_h: int = 96):
    """Trim transparent margins while preserving native pixel art resolution."""
    img = Image.open(io.BytesIO(raw)).convert("RGBA")
    bbox = img.getbbox()
    if bbox:
        img = img.crop(bbox)
    w, h = img.size
    if w > max_w or h > max_h:
        scale = min(max_w / w, max_h / h)
        nw = max(1, int(round(w * scale)))
        nh = max(1, int(round(h * scale)))
        img = img.resize((nw, nh), Image.Resampling.NEAREST)
    w, h = img.size
    pixels = list(img.get_flattened_data() if hasattr(img, "get_flattened_data") else img.getdata())

    # Build palette of opaque colors (alpha >= 128). Index 0 = transparent.
    color_to_idx = {}
    palette = []
    indexed = bytearray(w * h)

    for i, (r, g, b, a) in enumerate(pixels):
        if a < 128:
            indexed[i] = 0
            continue
        rgb = (r, g, b)
        idx = color_to_idx.get(rgb)
        if idx is None:
            if len(palette) >= 255:
                # Quantize slightly to nearest existing color if sprite has > 255 unique RGBs
                best_idx = 1
                best_dist = 10**9
                for p_i, (pr, pg, pb) in enumerate(palette):
                    d = (r - pr) ** 2 + (g - pg) ** 2 + (b - pb) ** 2
                    if d < best_dist:
                        best_dist = d
                        best_idx = p_i + 1
                idx = best_idx
            else:
                palette.append(rgb)
                idx = len(palette)
                color_to_idx[rgb] = idx
        indexed[i] = idx

    return w, h, palette, bytes(indexed)


def fetch_one(pid: int, shiny: bool):
    sub = "shiny/" if shiny else ""
    url = f"https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/pokemon/{sub}{pid}.png"
    res = subprocess.run(
        ["curl", "-fsSL", "--retry", "3", "--max-time", "20", url],
        check=True,
        capture_output=True,
    )
    w, h, palette, indexed = process_png_bytes(res.stdout)
    return pid, shiny, w, h, palette, indexed


def build_sprites_bin() -> None:
    ASSETS_DIR.mkdir(parents=True, exist_ok=True)
    tasks = []
    for pid in range(1, 152):
        tasks.append((pid, False))
        tasks.append((pid, True))

    results = []
    print(f"Downloading & packing {len(tasks)} official pixel sprites from PokeAPI...")
    with concurrent.futures.ThreadPoolExecutor(max_workers=16) as pool:
        futures = {pool.submit(fetch_one, pid, shiny): (pid, shiny) for pid, shiny in tasks}
        done = 0
        for fut in concurrent.futures.as_completed(futures):
            pid, shiny = futures[fut]
            res = fut.result()
            results.append(res)
            done += 1
            if done % 50 == 0 or done == len(tasks):
                print(f"  packed {done}/{len(tasks)} sprites...")

    results.sort(key=lambda r: (r[0], 1 if r[1] else 0))

    raw_stream = bytearray()
    for pid, shiny, w, h, palette, indexed in results:
        variant = 1 if shiny else 0
        raw_stream.extend(struct.pack("<HBBBB", pid, variant, w, h, len(palette)))
        for r, g, b in palette:
            raw_stream.extend(bytes((r, g, b)))
        raw_stream.extend(indexed)

    compressed = zlib.compress(bytes(raw_stream), level=9)
    header = b"PKSP" + struct.pack("<BH", 1, len(results))
    out_path = ASSETS_DIR / "gen1_sprites.bin"
    with open(out_path, "wb") as f:
        f.write(header)
        f.write(compressed)
    print(
        f"Wrote {out_path} ({len(results)} sprites, raw={len(raw_stream)/1024:.1f} KB, "
        f"packed={out_path.stat().st_size/1024:.1f} KB)"
    )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--skip-sprites", action="store_true")
    args = parser.parse_args()
    build_pokedex_json()
    if not args.skip_sprites:
        build_sprites_bin()


if __name__ == "__main__":
    main()
