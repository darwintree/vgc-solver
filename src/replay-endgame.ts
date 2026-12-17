import * as fs from 'node:fs';
import * as path from 'node:path';
import {Teams, toID, type Battle, type PokemonSet} from '@pkmn/sim';
import {createChampionsModBattle} from './engine/ruleset';

export interface ReplayEndgameCase {
  id: string;
  shortId: string;
  targetTurn: number;
  finalTurn: number;
  rem: number;
  shape: string;
  battle: Battle;
  hpEvidence: {token: string; candidates: number[]}[];
}

function neutralBoosts() {
  return {atk: 0, def: 0, spa: 0, spd: 0, spe: 0, accuracy: 0, evasion: 0};
}

// Champions public HP is floored, with colour markers at 20% and 50%.
// Return every compatible integer for this max HP, not a claim about hidden EVs.
export function publicHpCandidates(maxHp: number, token: string): number[] {
  const match = /^(\d+)\/100([gyr]?)$/.exec(token);
  if (!match) return [];
  const pct = Number(match[1]);
  const result: number[] = [];
  for (let hp = 1; hp <= maxHp; hp++) {
    if ((Math.floor(100 * hp / maxHp) || 1) !== pct) continue;
    const mark = pct === 20 ? (hp * 5 > maxHp ? 'y' : 'r')
      : pct === 50 ? (hp * 2 > maxHp ? 'g' : 'y') : '';
    if (!match[2] || match[2] === mark) result.push(hp);
  }
  return result;
}

function speciesBase(details: string): string {
  return details.split(',')[0].trim();
}

function parseHpFraction(hpStr: string | undefined): {pct: number; status: string} {
  if (!hpStr) return {pct: 100, status: ''};
  const parts = hpStr.trim().split(/\s+/);
  const rawStatus = parts[1] || '';
  if (parts[0] === '0' || parts[0].startsWith('0/')) return {pct: 0, status: 'fnt'};
  const m = parts[0].match(/^(\d+)\/(\d+)[gyr]?$/);
  if (!m || Number(m[2]) <= 0) return {pct: 100, status: rawStatus};
  return {pct: (Number(m[1]) / Number(m[2])) * 100, status: rawStatus};
}

function findSetBySpecies(team: PokemonSet[], speciesName: string): PokemonSet | null {
  const id = toID(speciesName);
  const exact = team.find(s => toID(s.species) === id);
  if (exact) return exact;
  return team.find(s => id.startsWith(toID(s.species)) || toID(s.species).startsWith(id)) || null;
}

function parseSlotToken(token: string | undefined): {sideKey: 'p1' | 'p2'; sideIdx: 0 | 1; slot: number} | null {
  if (!token) return null;
  const m = token.match(/^(p1|p2)([ab]):/);
  if (!m) return null;
  const sideKey = m[1] as 'p1' | 'p2';
  return {sideKey, sideIdx: sideKey === 'p1' ? 0 : 1, slot: m[2] === 'a' ? 0 : 1};
}

/**
 * Extract an endgame Battle at `finalTurn - (rem - 1)` from a Champions replay,
 * aligned with `scripts/vgc-endgame-bench.mjs`.
 */
export function extractReplayEndgameState(
  replayPath: string,
  rem = 2,
  includeForfeit = false
): ReplayEndgameCase | null {
  const raw = JSON.parse(fs.readFileSync(replayPath, 'utf8'));
  const lines = String(raw.log || '').split('\n');
  if (!includeForfeit && lines.some(l => l.startsWith('|-message|') && l.includes('forfeited'))) {
    return null;
  }

  let finalTurn = 0;
  for (const line of lines) {
    if (line.startsWith('|turn|')) {
      const t = Number(line.split('|')[2]);
      if (t > finalTurn) finalTurn = t;
    }
  }
  const targetTurn = finalTurn - (rem - 1);
  if (targetTurn < 1) return null;

  const showteams: {p1: PokemonSet[]; p2: PokemonSet[]} = {p1: [], p2: []};
  for (const line of lines) {
    if (line.startsWith('|showteam|p1|')) {
      showteams.p1 = Teams.unpack(line.slice('|showteam|p1|'.length)) || [];
    } else if (line.startsWith('|showteam|p2|')) {
      showteams.p2 = Teams.unpack(line.slice('|showteam|p2|'.length)) || [];
    }
  }
  if (!showteams.p1.length || !showteams.p2.length) return null;

  interface MonTrack {
    set: PokemonSet;
    speciesKey: string;
    pct: number;
    hpToken: string;
    fainted: boolean;
    status: string;
    boosts: Record<string, number>;
    itemConsumed: boolean;
    megaEvolved: boolean;
    ppUsed: Map<string, number>;
  }

  const sides = {
    p1: {
      revealed: new Map<string, MonTrack>(),
      active: [null as string | null, null as string | null],
      megaUsed: false,
      tailwindTurns: 0,
      reflectTurns: 0,
      lightScreenTurns: 0,
      auroraVeilTurns: 0,
      stealthRock: false,
      spikes: 0,
    },
    p2: {
      revealed: new Map<string, MonTrack>(),
      active: [null as string | null, null as string | null],
      megaUsed: false,
      tailwindTurns: 0,
      reflectTurns: 0,
      lightScreenTurns: 0,
      auroraVeilTurns: 0,
      stealthRock: false,
      spikes: 0,
    },
  };
  const field = {
    weather: '',
    weatherTurns: 0,
    terrain: '',
    terrainTurns: 0,
    trickRoomTurns: 0,
  };

  const ensureMon = (sideKey: 'p1' | 'p2', speciesName: string) => {
    const set = findSetBySpecies(showteams[sideKey], speciesName);
    if (!set) return null;
    const key = toID(set.species);
    let mon = sides[sideKey].revealed.get(key);
    if (!mon) {
      mon = {
        set,
        speciesKey: key,
        pct: 100,
        hpToken: '100/100',
        fainted: false,
        status: '',
        boosts: neutralBoosts(),
        itemConsumed: false,
        megaEvolved: false,
        ppUsed: new Map(),
      };
      sides[sideKey].revealed.set(key, mon);
    }
    return mon;
  };

  const getActiveMon = (token: string | undefined) => {
    const pos = parseSlotToken(token);
    if (!pos) return null;
    const key = sides[pos.sideKey].active[pos.slot];
    return key ? sides[pos.sideKey].revealed.get(key) || null : null;
  };

  for (const line of lines) {
    if (!line.startsWith('|')) continue;
    const parts = line.split('|');
    const cmd = parts[1];

    if (cmd === 'turn') {
      if (Number(parts[2]) >= targetTurn) break;
      continue;
    }
    if (cmd === 'upkeep') {
      if (field.weatherTurns > 0 && --field.weatherTurns === 0) field.weather = '';
      if (field.terrainTurns > 0 && --field.terrainTurns === 0) field.terrain = '';
      if (field.trickRoomTurns > 0) field.trickRoomTurns--;
      for (const sk of ['p1', 'p2'] as const) {
        const s = sides[sk];
        if (s.tailwindTurns > 0) s.tailwindTurns--;
        if (s.reflectTurns > 0) s.reflectTurns--;
        if (s.lightScreenTurns > 0) s.lightScreenTurns--;
        if (s.auroraVeilTurns > 0) s.auroraVeilTurns--;
      }
      continue;
    }

    if (cmd === 'switch' || cmd === 'drag') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) continue;
      const mon = ensureMon(pos.sideKey, speciesBase(parts[3] || ''));
      if (!mon) continue;
      mon.boosts = neutralBoosts();
      const prev = getActiveMon(parts[2]);
      if (prev) prev.boosts = neutralBoosts();
      mon.hpToken = parts[4]?.split(' ')[0];
      const hp = parseHpFraction(parts[4]);
      mon.pct = hp.pct;
      if (hp.status === 'fnt') mon.fainted = true;
      else mon.status = hp.status;
      sides[pos.sideKey].active[pos.slot] = mon.speciesKey;
    } else if (cmd === '-damage' || cmd === '-heal' || cmd === '-sethp') {
      const mon = getActiveMon(parts[2]);
      if (!mon) continue;
      mon.hpToken = parts[3]?.split(' ')[0];
      const hp = parseHpFraction(parts[3]);
      mon.pct = hp.pct;
      if (hp.status === 'fnt') mon.fainted = true;
      else if (hp.status) mon.status = hp.status;
    } else if (cmd === 'faint') {
      const mon = getActiveMon(parts[2]);
      if (!mon) continue;
      mon.pct = 0;
      mon.fainted = true;
      mon.status = 'fnt';
    } else if (cmd === '-status') {
      const mon = getActiveMon(parts[2]);
      if (mon) mon.status = parts[3] || '';
    } else if (cmd === '-curestatus') {
      const mon = getActiveMon(parts[2]);
      if (mon) mon.status = '';
    } else if (cmd === '-boost' || cmd === '-unboost') {
      const mon = getActiveMon(parts[2]);
      const stat = parts[3] || '';
      const amt = Number(parts[4] || 0);
      if (mon && stat in mon.boosts) {
        const delta = cmd === '-boost' ? amt : -amt;
        mon.boosts[stat] = Math.max(-6, Math.min(6, mon.boosts[stat] + delta));
      }
    } else if (cmd === '-setboost') {
      const mon = getActiveMon(parts[2]);
      const stat = parts[3] || '';
      const amt = Number(parts[4] || 0);
      if (mon && stat in mon.boosts) mon.boosts[stat] = Math.max(-6, Math.min(6, amt));
    } else if (cmd === '-clearallboost') {
      for (const sk of ['p1', 'p2'] as const) {
        for (const k of sides[sk].active) {
          const m = k ? sides[sk].revealed.get(k) : null;
          if (m) m.boosts = neutralBoosts();
        }
      }
    } else if (cmd === '-clearboost') {
      const mon = getActiveMon(parts[2]);
      if (mon) mon.boosts = neutralBoosts();
    } else if (cmd === '-clearnegativeboost') {
      const mon = getActiveMon(parts[2]);
      if (mon) {
        for (const k of Object.keys(mon.boosts)) {
          if (mon.boosts[k] < 0) mon.boosts[k] = 0;
        }
      }
    } else if (cmd === '-enditem') {
      const mon = getActiveMon(parts[2]);
      if (mon) mon.itemConsumed = true;
    } else if (cmd === '-mega') {
      const pos = parseSlotToken(parts[2]);
      const mon = getActiveMon(parts[2]);
      if (pos && mon) {
        sides[pos.sideKey].megaUsed = true;
        mon.megaEvolved = true;
      }
    } else if (cmd === 'move') {
      const mon = getActiveMon(parts[2]);
      const moveId = toID(parts[3] || '');
      if (mon && moveId) mon.ppUsed.set(moveId, (mon.ppUsed.get(moveId) || 0) + 1);
    } else if (cmd === '-weather') {
      const w = parts[2] || '';
      if (w === 'none') {
        field.weather = '';
        field.weatherTurns = 0;
      } else if (!parts.includes('[upkeep]')) {
        field.weather = toID(w);
        field.weatherTurns = 5;
      }
    } else if (cmd === '-fieldstart') {
      const id = toID((parts[2] || '').replace(/^move:\s*/i, ''));
      if (id.endsWith('terrain')) { field.terrain = id; field.terrainTurns = 5; }
      else if (id === 'trickroom') { field.trickRoomTurns = 5; }
    } else if (cmd === '-fieldend') {
      const id = toID((parts[2] || '').replace(/^move:\s*/i, ''));
      if (id === field.terrain) { field.terrain = ''; field.terrainTurns = 0; }
      else if (id === 'trickroom') { field.trickRoomTurns = 0; }
    } else if (cmd === '-sidestart') {
      const sk = (parts[2] || '').slice(0, 2);
      const eff = toID((parts[3] || '').replace(/^move:\s*/i, ''));
      if (sk === 'p1' || sk === 'p2') {
        if (eff === 'tailwind') sides[sk].tailwindTurns = 4;
        else if (eff === 'reflect') sides[sk].reflectTurns = 5;
        else if (eff === 'lightscreen') sides[sk].lightScreenTurns = 5;
        else if (eff === 'auroraveil') sides[sk].auroraVeilTurns = 5;
        else if (eff === 'stealthrock') sides[sk].stealthRock = true;
        else if (eff === 'spikes') sides[sk].spikes = Math.min(3, sides[sk].spikes + 1);
      }
    } else if (cmd === '-sideend') {
      const sk = (parts[2] || '').slice(0, 2);
      const eff = toID((parts[3] || '').replace(/^move:\s*/i, ''));
      if (sk === 'p1' || sk === 'p2') {
        if (eff === 'tailwind') sides[sk].tailwindTurns = 0;
        else if (eff === 'reflect') sides[sk].reflectTurns = 0;
        else if (eff === 'lightscreen') sides[sk].lightScreenTurns = 0;
        else if (eff === 'auroraveil') sides[sk].auroraVeilTurns = 0;
        else if (eff === 'stealthrock') sides[sk].stealthRock = false;
        else if (eff === 'spikes') sides[sk].spikes = 0;
      }
    }
  }

  const buildSideRoster = (sk: 'p1' | 'p2') => {
    const s = sides[sk];
    const faintedCount = [...s.revealed.values()].filter(m => m.fainted).length;
    const aliveExpected = 4 - faintedCount;
    const revealedAlive = [...s.revealed.values()].filter(m => !m.fainted);
    if (revealedAlive.length < aliveExpected) return null;
    if (aliveExpected < 1 || aliveExpected > 3) return null;

    const ordered: MonTrack[] = [];
    const used = new Set<string>();
    for (let sl = 0; sl < 2; sl++) {
      const k = s.active[sl];
      if (k && s.revealed.has(k) && !s.revealed.get(k)!.fainted) {
        ordered.push(s.revealed.get(k)!);
        used.add(k);
      }
    }
    for (const m of revealedAlive) {
      if (!used.has(m.speciesKey)) ordered.push(m);
    }
    return ordered;
  };

  const r1 = buildSideRoster('p1');
  const r2 = buildSideRoster('p2');
  if (!r1 || !r2) return null;

  const makeTeam = (roster: MonTrack[], sk: 'p1' | 'p2') => {
    const sets = roster.map(m => ({
      name: m.set.name || m.set.species,
      species: m.set.species,
      item: m.itemConsumed ? '' : (m.set.item || ''),
      ability: m.set.ability || '',
      moves: (m.set.moves || []).slice(0, 4),
      nature: m.set.nature || 'Serious',
      evs: {hp: 0, atk: 0, def: 0, spa: 0, spd: 0, spe: 0},
      ivs: {hp: 31, atk: 31, def: 31, spa: 31, spd: 31, spe: 31},
      level: m.set.level || 50,
    }));
    if (sets.length === 1) {
      const faintedMon = [...sides[sk].revealed.values()].find(m => m.fainted) || {set: showteams[sk][0]};
      sets.push({
        name: faintedMon.set.name || faintedMon.set.species,
        species: faintedMon.set.species,
        item: '',
        ability: faintedMon.set.ability || '',
        moves: (faintedMon.set.moves || []).slice(0, 4),
        nature: faintedMon.set.nature || 'Serious',
        evs: {hp: 0, atk: 0, def: 0, spa: 0, spd: 0, spe: 0},
        ivs: {hp: 31, atk: 31, def: 31, spa: 31, spd: 31, spe: 31},
        level: faintedMon.set.level || 50,
      });
    }
    return sets;
  };

  const battle = createChampionsModBattle(makeTeam(r1, 'p1'), makeTeam(r2, 'p2'), {doubles: true});

  const hpEvidence: ReplayEndgameCase['hpEvidence'] = [];
  const applyRoster = (side: any, sk: 'p1' | 'p2', roster: MonTrack[]) => {
    const sInfo = sides[sk];
    if (roster.length === 1 && side.pokemon.length > 1) {
      const fnt = side.pokemon[1];
      fnt.hp = 0;
      fnt.fainted = true;
      fnt.status = 'fnt';
      side.pokemonLeft = 1;
    }
    for (let i = 0; i < roster.length; i++) {
      const m = roster[i];
      const p = side.pokemon[i];
      if (!p) continue;
      const candidates = publicHpCandidates(p.maxhp, m.hpToken);
      hpEvidence.push({token: m.hpToken, candidates});
      // Deterministic representative for benchmarking. Keep incompatible reports
      // explicit in hpEvidence when the projected max HP cannot produce a token.
      p.hp = candidates[0] ?? Math.max(1, Math.min(p.maxhp, Math.round((p.maxhp * m.pct) / 100)));
      if (m.status && m.status !== 'fnt') {
        p.status = m.status;
        p.statusState = {id: m.status, target: p};
        if (m.status === 'tox') p.statusState.stage = 1;
        if (m.status === 'slp') {
          p.statusState.time = 2;
          p.statusState.startTime = 2;
        }
      }
      for (const slot of p.moveSlots) {
        const used = m.ppUsed.get(slot.id) || 0;
        if (used > 0) slot.pp = Math.max(0, slot.maxpp - used);
      }
      if (m.megaEvolved && m.set.item) {
        const item = battle.dex.items.get(m.set.item);
        if (item && (item as any).megaStone) {
          const ms = (item as any).megaStone;
          const targetForme = typeof ms === 'string' ? ms : Object.values(ms)[0];
          if (targetForme) {
            p.formeChange(targetForme, null, true);
            p.canMegaEvo = null;
          }
        }
      }
    }
    if (sInfo.megaUsed) {
      for (const p of side.pokemon) p.canMegaEvo = null;
    }
    if (sInfo.tailwindTurns > 0) side.sideConditions.tailwind = {id: 'tailwind', duration: sInfo.tailwindTurns};
    if (sInfo.reflectTurns > 0) side.sideConditions.reflect = {id: 'reflect', duration: sInfo.reflectTurns};
    if (sInfo.lightScreenTurns > 0) side.sideConditions.lightscreen = {id: 'lightscreen', duration: sInfo.lightScreenTurns};
    if (sInfo.auroraVeilTurns > 0) side.sideConditions.auroraveil = {id: 'auroraveil', duration: sInfo.auroraVeilTurns};
    if (sInfo.stealthRock) side.sideConditions.stealthrock = {id: 'stealthrock'};
    if (sInfo.spikes > 0) side.sideConditions.spikes = {id: 'spikes', layers: sInfo.spikes};
  };

  applyRoster(battle.p1, 'p1', r1);
  applyRoster(battle.p2, 'p2', r2);
  // Battle creation sends out the reconstructed leads in their base forms.
  // Restore all stages, including zero, after both teams' form changes.
  for (const [side, roster] of [[battle.p1, r1], [battle.p2, r2]] as const) {
    roster.forEach((m, i) => Object.assign(side.pokemon[i].boosts, m.boosts));
  }

  if (field.weather) {
    (battle.field as any).weather = field.weather;
    (battle.field as any).weatherState = {id: field.weather, duration: Math.max(1, field.weatherTurns)};
  }
  if (field.terrain) {
    (battle.field as any).terrain = field.terrain;
    (battle.field as any).terrainState = {id: field.terrain, duration: Math.max(1, field.terrainTurns)};
  }
  if (field.trickRoomTurns > 0) {
    (battle.field as any).pseudoWeather.trickroom = {id: 'trickroom', duration: field.trickRoomTurns};
  }

  const id = raw.id || path.basename(replayPath, '.json');
  return {
    id,
    shortId: id.split('-').pop() || id,
    targetTurn,
    finalTurn,
    rem,
    shape: `${r1.length}v${r2.length}`,
    battle,
    hpEvidence,
  };
}
