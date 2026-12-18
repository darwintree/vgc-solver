// Sampling only. No simulated turns, solve results, costs or answer-dependent filters.
import assert from 'node:assert/strict';
import {readFileSync, readdirSync} from 'node:fs';
import {join} from 'node:path';
import {Teams, toID} from '@pkmn/sim';
import {getChampionsDex} from '../../dist/src/engine/ruleset.js';
import {sha} from './inputs.mjs';

const key = xs => xs.toSorted().join('+');
const dex = getChampionsDex();
const base = name => toID(dex.species.get(name).baseSpecies);
const words = s => s.trim().split(/\s+/);

// The pools share no base species, even after folding regional forms.
const pools = {
  dev: words(`scizor sableye lycanrocdusk houndstone medicham infernape gourgeist
    tyrantrum rhyperior skarmory golurk toxtricity mamoswine snorlax gallade
    appletun noivern aggron banette staraptor persian azumarill grapploct
    beedrill pidgeot passimian dondozo metagross`),
  frozen: words(`kleavor pangoro grimmsnarl gogoat trevenant samurotthisui furfrou
    perrserker toxicroak conkeldurr pawmot diggersby emboar annihilape
    arcaninehisui barbaracle farfetchd ariados toucannon wyrdeer falinks
    maushold roserade watchog inteleon wigglytuff typhlosionhisui espathra`),
};
const abilities = words(`hugepower purepower technician sharpness toughclaws ironfist reckless
  sniper defiant solidrock thickfat furcoat fluffy unaware grasspelt heavymetal lightmetal
  strongjaw keeneye frisk anticipation flashfire`);
const attacks = words(`accelerock aerialace aquajet aquatail bravebird bulletpunch darkestlariat
  doubleedge dragonclaw drainpunch drillpeck extremespeed fakeout grassyglide headsmash
  highhorsepower hornleech iceshard kowtowcleave lastrespects leechlife lowkick machpunch
  megahorn megakick powerwhip quickattack sacredsword seedbomb shadowpunch shadowsneak
  smartstrike suckerpunch wavecrash wildcharge woodhammer xscissor`);
const catalog = names => names.map(id => {
  const species = dex.species.get(id);
  const learn = dex.data.Learnsets[id]?.learnset;
  const options = Object.values(species.abilities).map(toID);
  const ability = abilities.find(a => options.includes(a));
  const moves = attacks.filter(m => learn?.[m] && !dex.moves.get(m).isNonstandard);
  assert(species.exists && !species.isNonstandard && ability && learn?.protect && moves.length >= 2, id);
  return {id, species, base: base(id), ability, moves, dance: !!learn.swordsdance};
});

// Rows specify the two leads, their partners, their HP and moveset sizes. The
// two sides and their slots are then independently randomized, with timers.
const profiles = [
  ['priority',    [15, 30], [2,2,2,2], ['quick', '', 'quick', ''],    'none'],
  ['protect',     [20, 38], [2,3,2,3], ['hit', '', 'hit', ''],        'all'],
  ['fake-out',    [25, 50], [3,3,3,3], ['fakeout', '', 'fakeout',''], 'leads'],
  ['accuracy',    [30, 55], [3,3,3,3], ['miss', '', 'miss', ''],      'none'],
  ['immunity',    [28, 54], [3,3,3,3], ['ghost', '', 'normal', ''],   'leads'],
  ['speed-tie',   [40, 65], [3,3,3,3], ['hit', '', 'hit', ''],        'all'],
  ['weight',      [35, 70], [3,4,3,4], ['lowkick', '', 'drain', ''],  'all'],
  ['tailwind',    [42, 72], [4,3,4,3], ['hit', '', 'quick', ''],      'leads'],
  ['recoil-orb',  [38, 70], [4,3,4,3], ['recoil', '', 'drain', ''],   'all'],
  ['sucker',      [40, 75], [4,3,4,3], ['suckerpunch','','dance',''], 'all'],
  ['grass',       [45, 80], [4,4,4,4], ['grassyglide','','drain',''], 'all'],
  ['stages',      [50, 80], [4,4,4,4], ['dance', '', 'dance', ''],    'all'],
  ['bulk',        [70, 98], [4,4,4,4], ['bulk', '', 'miss', ''],       'all'],
  ['no-protect',  [52, 82], [4,4,4,4], ['quick', '', 'quick', ''],    'none'],
  ['two-timers',  [60, 95], [4,4,4,4], ['grassyglide','','fakeout',''], 'leads'],
  ['full-hp',     [100,100],[4,4,4,4], ['drain', 'quick', 'recoil', 'quick'], 'all'],
];

const replayDir = 'data/champions-replays/doubles';
const trainingDir = '.pruning-cache/train-replays/doubles';

// Exclude every within-sheet pair, including pairs not actually sent out.
// A four-species subset of the union is also excluded under any repartition.
function exclusions(trainReplays) {
  const pairs = new Set(), moves = new Set(), rosters = [];
  const provenance = [];
  // Keep the corpus identifiers in the index stable when the input is relocated.
  for (const [dir, source, expected] of [
    [replayDir, replayDir, 30],
    [trainingDir, trainReplays, 240],
  ]) {
    const files = readdirSync(source).filter(n => n.endsWith('.json')).sort();
    assert.equal(files.length, expected, 'Review changed replay corpus: ' + source);
    for (const name of files) {
      const {log} = JSON.parse(readFileSync(join(source, name)));
      const sheets = log.split('\n').filter(l => /^\|showteam\|p[12]\|/.test(l));
      assert.equal(sheets.length, 2, name);
      const roster = new Set();
      for (const line of sheets) {
        const team = Teams.unpack(line.slice('|showteam|p1|'.length));
        assert(team?.length >= 4, name);
        for (const p of team) {
          roster.add(base(p.species));
          moves.add(key(p.moves.map(toID)));
          for (const q of team) if (p !== q) pairs.add(key([base(p.species), base(q.species)]));
        }
      }
      rosters.push(roster);
    }
    provenance.push({dir, count: files.length, idsSha256: sha(files.join('\n'))});
  }
  // Treat literal species mentioned in the same TS test as potential partners.
  const names = new Set(Object.values(pools).flat().map(base));
  for (const name of readdirSync('test').filter(n => n.endsWith('.ts')).sort()) {
    const text = readFileSync(join('test', name), 'utf8');
    for (const block of text.split(/^\s*(?:test|it)\s*\(/m)) {
      const literals = s => [...s.matchAll(/['"`]([^'"`\r\n]{1,40})['"`]/g)].map(m => toID(m[1]));
      const ids = [...new Set(literals(block).filter(x => names.has(x) || pools.dev.includes(x) ||
        pools.frozen.includes(x)).map(base))];
      for (const x of ids) for (const y of ids) if (x !== y) pairs.add(key([x, y]));
      for (const m of block.matchAll(/\bmoves\s*:\s*\[([^\]]+)\]/g)) moves.add(key(literals(m[1])));
    }
  }
  return {pairs, moves, rosters, provenance};
}

// Draw from a fresh deterministic stream for each profile.
function random(label) {
  let x = parseInt(sha(label).slice(0, 8), 16) || 1;
  const below = n => {
    x ^= x << 13;
    x ^= x >>> 17;
    x ^= x << 5;
    return Math.floor((x >>> 0) * n / 2 ** 32);
  };
  const shuffle = xs => {
    const out = [...xs];
    for (let i = out.length - 1; i > 0; --i) {
      const j = below(i + 1);
      [out[i], out[j]] = [out[j], out[i]];
    }
    return out;
  };
  return {below, shuffle};
}

function qualifies(role, id) {
  const m = dex.moves.get(id);
  switch (role) {
    case 'quick': return m.priority > 0 && !['suckerpunch', 'fakeout'].includes(id);
    case 'normal': return m.type === 'Normal' && m.priority === 0;
    case 'miss': return m.accuracy !== true && m.accuracy < 100;
    case 'drain': return !!m.drain;
    case 'recoil': return !!m.recoil;
    case 'hit': return m.priority === 0 && m.basePower >= 60;
    default: return id === role;
  }
}

const items = {
  Normal: 'silkscarf', Grass: 'miracleseed', Electric: 'magnet', Water: 'mysticwater',
  Ice: 'nevermeltice', Flying: 'sharpbeak', Steel: 'metalcoat', Ghost: 'spelltag',
  Fighting: 'blackbelt', Dragon: 'dragonfang', Bug: 'silverpowder', Ground: 'softsand',
  Dark: 'blackglasses', Rock: 'hardstone',
};

function sample(profile, split, rng, candidates, denied, seen, balance) {
  const [kind, [min, max], sizes, roles, guards] = profile;
  const {below, shuffle} = rng;
  const mons = [];
  for (const [i, role] of roles.entries()) {
    const guard = guards === 'all' || (guards === 'leads' && i % 2 === 0);
    const attackCount = sizes[i] - Number(guard) - Number(role === 'dance');
    const eligible = candidates.filter(p => {
      if (mons.some(m => m.base === p.base) || p.moves.length < attackCount) return false;
      if (kind === 'speed-tie' && i === 2 && p.species.baseStats.spe !== mons[0].speed) return false;
      if (i % 2 && denied.pairs.has(key([mons[i - 1].base, p.base]))) return false;
      if (role === 'ghost') return p.species.types.includes('Ghost');
      if (role === 'bulk') return p.id === (split === 'dev' ? 'houndstone' : 'furfrou');
      if (role === 'dance') return p.dance;
      return !role || p.moves.some(m => qualifies(role, m));
    });
    if (!eligible.length) return null;
    const useCount = p => seen.counts.get(p.base) ?? 0;
    const order = shuffle(eligible);
    if (balance) order.sort((a, b) => useCount(a) - useCount(b));
    const p = order[0];
    const attacks = shuffle(p.moves);
    const first = role === 'bulk' && split === 'dev' ? 'lastrespects'
      : attacks.find(m => qualifies(role, m)) ?? attacks[0];
    const moves = [first, ...attacks.filter(m => m !== first).slice(0, attackCount - 1)];
    if (moves.every(m => ['fakeout', 'suckerpunch'].includes(m))) return null;
    if (role === 'dance') moves.push('swordsdance');
    if (guard) moves.push('protect');
    if (denied.moves.has(key(moves))) return null;
    const item = kind === 'recoil-orb' && i === 0 ? 'lifeorb'
      : below(3) ? items[dex.moves.get(first).type] : '';
    const tie = kind === 'speed-tie' && i % 2 === 0;
    const spe = tie ? 16 : [2, 12, 24, 32][below(4)];
    const hpPct = min + below(max - min + 1);
    const evs = {hp: 34 - spe, atk: 32, def: 0, spa: 0, spd: 0, spe};
    mons.push({
      base: p.base, speed: p.species.baseStats.spe, hpPct, role,
      atk: kind === 'stages' && i % 2 === 0 ? (i === 0 ? -1 : 1) : 0,
      def: kind === 'stages' && i % 2 !== 0 ? (i === 1 ? 1 : -1) : 0,
      set: {name: p.species.name, species: p.species.name, level: 50, ability: p.ability,
        gender: p.species.gender || 'M',
        nature: tie || below(2) ? 'Adamant' : 'Jolly', evs, moves: shuffle(moves),
        item: (i % 2 && mons[i - 1].set.item === item) ? '' : item || ''},
    });
  }
  if (denied.rosters.some(r => mons.every(m => r.has(m.base)))) return null;
  const teams = [mons.slice(0, 2), mons.slice(2)];
  const pairs = teams.map(t => key(t.map(m => m.base)));
  const actions = teams.map(t => t.map(m => key(m.set.moves)).sort().join('|'));
  if (pairs.some(k => seen.pairs.has(k)) || actions.some(k => seen.actions.has(k)) ||
      actions[0] === actions[1]) return null;
  for (const p of pairs) seen.pairs.add(p);
  for (const a of actions) seen.actions.add(a);
  for (const {base} of mons) seen.counts.set(base, (seen.counts.get(base) ?? 0) + 1);
  const sides = shuffle(teams.map((team, i) => ({
    team: shuffle(team), tailwind: i === 0 && ['tailwind', 'two-timers'].includes(kind) ? 1 + below(2) : 0,
  })));
  return {kind, hpRange: [min, max], sides, grassy: kind === 'grass' ? 2 : kind === 'two-timers' ? 1 : 0};
}

// The plan hash covers both splits, even when only one is emitted.
export function design(seed, trainReplays = trainingDir) {
  const denied = exclusions(trainReplays);
  const seen = {pairs: new Set(), actions: new Set(), counts: new Map()};
  const splitSpecies = Object.values(pools).map(names => new Set(names.map(base)));
  assert.equal(splitSpecies[0].intersection(splitSpecies[1]).size, 0);
  const cases = [];
  for (const [split, pool] of Object.entries(pools)) {
    const candidates = catalog(pool);
    for (const [i, profile] of profiles.entries()) {
      const id = String(i + 1).padStart(2, '0') + '-' + profile[0];
      const rng = random([seed, split, id].join('/'));
      let entry;
      for (let trial = 0; trial < 2000 && !entry; trial++) {
        entry = sample(profile, split, rng, candidates, denied, seen, trial < 40);
      }
      assert(entry, 'Cannot realize profile ' + split + '/' + id);
      cases.push({split, id, ...entry});
    }
    // Never reuse a complete individual moveset across splits, irrespective
    // of species, slot, move order, HP or item. No battle outcomes are read.
    for (const c of cases.filter(c => c.split === split)) {
      for (const s of c.sides) for (const m of s.team) denied.moves.add(key(m.set.moves));
    }
  }
  assert.equal(seen.pairs.size, cases.length * 2);
  assert.equal(seen.actions.size, cases.length * 2);
  return {cases, planSha256: sha(JSON.stringify(cases)), provenance: denied.provenance};
}
