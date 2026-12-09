import {toID, type Battle, type ModData, type Species} from '@pkmn/sim';
import {
  activeMoves,
  activeStats,
  activeTypes,
  canRunInEngine,
  cloneState,
  compileContextFromBattle,
  compileItemSpec,
  createChampionsModBattle,
  effectiveSpeed,
  getChampionsDex,
  isAbilitySupported,
  isGrounded,
  isMoveSupported,
  legalSideActions,
  stateFromBattle,
  stepBattle,
  typeEffectiveness,
  type DynamicState,
  type MoveAction,
  type SideAction,
  type SlotAction,
  type StaticBattleContext,
} from '../engine';

const championsModData = require('@pkmn/mods/champions') as ModData & {
  Learnsets?: Record<string, {learnset?: Record<string, unknown>}>;
};

export type DataSplit = 'train' | 'holdout';
export type ChampionsVgcRuleset = 'regmd' | 'regmc';

export type VgcArchetype =
  | 'tailwind'
  | 'trick-room'
  | 'sun'
  | 'rain'
  | 'sand'
  | 'snow'
  | 'terrain'
  | 'intimidate-pivot'
  | 'bulky-offense';

export const VGC_ARCHETYPES: readonly VgcArchetype[] = [
  'tailwind',
  'trick-room',
  'sun',
  'rain',
  'sand',
  'snow',
  'terrain',
  'intimidate-pivot',
  'bulky-offense',
];

export const DEFAULT_SPLIT_SEED = 0x56474331; // 'VGC1'

export interface ChampionsStatSpread {
  hp: number;
  atk: number;
  def: number;
  spa: number;
  spd: number;
  spe: number;
}

export interface ChampionsPokemonSet {
  name: string;
  species: string;
  item: string;
  ability: string;
  moves: string[];
  nature: string;
  gender: '' | 'M' | 'F';
  /** In Champions mod, `evs` stores Level-50 Stat Points (0..32 each, sum <= 66). */
  evs: ChampionsStatSpread;
  ivs: ChampionsStatSpread;
  level: number;
}

export interface GeneratedTeam {
  archetype: VgcArchetype;
  sets: ChampionsPokemonSet[];
  speciesIds: string[];
  baseSpeciesIds: string[];
  megaSpeciesId: string | null;
}

export interface SpeciesSplit {
  seed: number;
  ruleset: ChampionsVgcRuleset;
  trainFamilies: ReadonlySet<string>;
  holdoutFamilies: ReadonlySet<string>;
  trainSpecies: ReadonlySet<string>;
  holdoutSpecies: ReadonlySet<string>;
  /** Maps every Mega species ID (and base species ID) back to its family ID. */
  megaToBase: ReadonlyMap<string, string>;
  stats: {
    totalFamilies: number;
    trainFamilies: number;
    holdoutFamilies: number;
    trainSpecies: number;
    holdoutSpecies: number;
    trainMegas: number;
    holdoutMegas: number;
  };
}

export interface GenerateSyntheticTeamOptions {
  split: DataSplit;
  seed: number;
  splitSeed?: number;
  archetype?: VgcArchetype;
  ruleset?: ChampionsVgcRuleset;
  allowMega?: boolean;
}

export interface GenerateSyntheticMatchupOptions {
  split: DataSplit;
  seed: number;
  splitSeed?: number;
  p1Archetype?: VgcArchetype;
  p2Archetype?: VgcArchetype;
  ruleset?: ChampionsVgcRuleset;
}

export interface SyntheticMatchup {
  split: DataSplit;
  seed: number;
  splitSeed: number;
  p1: GeneratedTeam;
  p2: GeneratedTeam;
  battle: Battle;
  ctx: StaticBattleContext;
  initialState: DynamicState;
}

export type RolloutPolicyKind = 'heuristic-greedy' | 'heuristic-softmax' | 'mixed-explore' | 'random';

export interface SampleTrainingStatesOptions {
  split: DataSplit;
  count: number;
  seed: number;
  splitSeed?: number;
  ruleset?: ChampionsVgcRuleset;
  minTurn?: number;
  maxTurn?: number;
  perturbations?: boolean;
  bothSides?: boolean;
  maxMatchups?: number;
}

export interface SampledTrainingState {
  ctx: StaticBattleContext;
  state: DynamicState;
  sideIdx: 0 | 1;
  turn: number;
  alive: [number, number];
  shape: string;
  split: DataSplit;
  matchupSeed: number;
  archetypes: [VgcArchetype, VgcArchetype];
  policyKind: RolloutPolicyKind;
  legalActionCount: number;
}

export interface SampleTrainingStatesResult {
  states: SampledTrainingState[];
  stats: {
    requested: number;
    collected: number;
    matchupsRun: number;
    totalTurnsStepped: number;
    forcedSwitchesSkipped: number;
    shapeCounts: Record<string, number>;
    turnCounts: Record<number, number>;
    policyCounts: Record<RolloutPolicyKind, number>;
    elapsedMs: number;
  };
}

// ============================================================================
// Deterministic Seeded PRNG (Mulberry32)
// ============================================================================

class SeededRng {
  private state: number;

  constructor(seed: number) {
    this.state = (seed >>> 0) || 1;
  }

  next(): number {
    let t = (this.state += 0x6d2b79f5);
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  }

  int(maxExclusive: number): number {
    if (maxExclusive <= 1) return 0;
    return Math.floor(this.next() * maxExclusive);
  }

  chance(prob: number): boolean {
    return this.next() < prob;
  }

  pick<T>(items: readonly T[]): T {
    return items[this.int(items.length)];
  }

  pickWeighted<T>(items: readonly {item: T; weight: number}[]): T {
    let total = 0;
    for (const x of items) {
      if (x.weight > 0) total += x.weight;
    }
    if (total <= 0) return items[0].item;
    let r = this.next() * total;
    for (const x of items) {
      if (x.weight <= 0) continue;
      r -= x.weight;
      if (r <= 0) return x.item;
    }
    return items[items.length - 1].item;
  }

  shuffle<T>(arr: T[]): T[] {
    for (let i = arr.length - 1; i > 0; i--) {
      const j = this.int(i + 1);
      const tmp = arr[i];
      arr[i] = arr[j];
      arr[j] = tmp;
    }
    return arr;
  }

  showdownSeed(): [number, number, number, number] {
    return [
      this.int(0x10000),
      this.int(0x10000),
      this.int(0x10000),
      this.int(0x10000),
    ];
  }
}

function mixSeed(a: number, b: number, c = 0): number {
  let h = (a ^ 0x9e3779b9) >>> 0;
  h = Math.imul(h ^ (b >>> 0), 0x85ebca6b) >>> 0;
  h = Math.imul(h ^ (c >>> 0), 0xc2b2ae35) >>> 0;
  return (h ^ (h >>> 16)) >>> 0 || 1;
}

// ============================================================================
// Champions Dex Catalog & Role Metadata
// ============================================================================

interface MegaOption {
  itemId: string;
  itemName: string;
  megaSpeciesId: string;
  megaSpecies: Species;
  megaAbilityId: string;
  megaAbilityName: string;
}

interface MoveEntry {
  id: string;
  name: string;
  type: string;
  category: 'Physical' | 'Special' | 'Status';
  basePower: number;
  accuracy: number;
  priority: number;
  target: string;
  spread: boolean;
  contact: boolean;
  sound: boolean;
  slicing: boolean;
  bite: boolean;
  punch: boolean;
  pulse: boolean;
  recoil: boolean;
  selfSwitch: boolean;
  hasSecondary: boolean;
  selfStatDrop: boolean;
  chargeMove: boolean;
}

interface SpeciesEntry {
  id: string;
  name: string;
  familyId: string;
  species: Species;
  types: readonly string[];
  abilities: readonly {id: string; name: string}[];
  legalMoves: readonly MoveEntry[];
  moveMap: ReadonlyMap<string, MoveEntry>;
  megas: readonly MegaOption[];
  bst: number;
  roles: ReadonlySet<RoleTag>;
}

type RoleTag =
  | 'rain-setter'
  | 'sun-setter'
  | 'sand-setter'
  | 'snow-setter'
  | 'terrain-setter'
  | 'redirector'
  | 'trick-room'
  | 'tailwind'
  | 'intimidate'
  | 'fake-out'
  | 'pivot'
  | 'screens'
  | 'weather-abuser'
  | 'mega';

interface Catalog {
  ruleset: ChampionsVgcRuleset;
  entries: readonly SpeciesEntry[];
  byId: ReadonlyMap<string, SpeciesEntry>;
  families: ReadonlyMap<string, readonly SpeciesEntry[]>;
  megaToBase: ReadonlyMap<string, string>;
  bannedItems: ReadonlySet<string>;
  legalNonMegaItems: ReadonlySet<string>;
}

const catalogCache = new Map<ChampionsVgcRuleset, Catalog>();
const splitCache = new Map<string, SpeciesSplit>();

const FULL_IVS: ChampionsStatSpread = {hp: 31, atk: 31, def: 31, spa: 31, spd: 31, spe: 31};

const PROTECT_MOVE_IDS = ['protect', 'detect', 'spikyshield', 'kingsshield', 'banefulbunker'] as const;
const PIVOT_MOVE_IDS = ['partingshot', 'uturn', 'voltswitch', 'flipturn', 'chillyreception'] as const;
const REDIRECT_MOVE_IDS = ['followme', 'ragepowder'] as const;
const SCREEN_MOVE_IDS = ['auroraveil', 'reflect', 'lightscreen'] as const;
const SPEED_CONTROL_SUPPORT_IDS = ['tailwind', 'trickroom', 'icywind', 'electroweb', 'thunderwave', 'stringshot', 'scaryface', 'bulldoze'] as const;
const DISRUPTION_MOVE_IDS = ['fakeout', 'taunt', 'encore', 'willowisp', 'yawn', 'sleeppowder', 'hypnosis', 'snarl', 'strugglebug', 'haze', 'helpinghand', 'wideguard', 'quickguard', 'pollenpuff'] as const;
const SETUP_MOVE_IDS = ['swordsdance', 'nastyplot', 'calmmind', 'bulkup', 'dragondance', 'quiverdance', 'shellsmash', 'irondefense', 'trailblaze', 'flamecharge'] as const;

const LOW_UTILITY_MOVES = new Set([
  'splash', 'celebrate', 'happyhour', 'holdhands', 'teleport', 'memento', 'healingwish',
  'lunarblessing', 'selfdestruct', 'explosion', 'mistyexplosion', 'finalgambit',
  'hyperbeam', 'gigaimpact', 'frenzyplant', 'blastburn', 'hydrocannon', 'rockwrecker',
  'roaroftime', 'prismaticlaser', 'meteorassault', 'eternabeam',
  'focuspunch', 'dreameater', 'nightmare', 'lastresort', 'belch', 'snore', 'sleeptalk',
  'bide', 'razorwind', 'skullbash', 'skyattack', 'fly', 'bounce', 'dig', 'dive', 'phantomforce', 'shadowforce',
  'metronome', 'assist', 'copycat', 'mefirst', 'mirrormove', 'naturepower',
  'frustration', 'return', 'hiddenpower', 'round', 'echoedvoice', 'attract', 'captivate',
  'frustration', 'confide', 'doubleteam', 'minimize', 'sandattack', 'smokescreen', 'flash', 'kinesis',
  'substitute', // allow occasionally via separate logic, keep out of random STAB/coverage
]);

const HIGH_VALUE_ABILITIES: Record<string, number> = {
  intimidate: 9,
  prankster: 9,
  drought: 8,
  drizzle: 8,
  sandstream: 8,
  snowwarning: 8,
  electricsurge: 8,
  grassysurge: 8,
  mistysurge: 8,
  psychicsurge: 8,
  goodasgold: 9,
  regenerator: 8,
  multiscale: 8,
  hugepower: 9,
  purepower: 9,
  adaptability: 8,
  sheerforce: 8,
  technician: 7,
  magicguard: 8,
  unaware: 8,
  defiant: 8,
  competitive: 8,
  stamina: 8,
  disguise: 9,
  guts: 7,
  thickfat: 7,
  levitate: 7,
  flashfire: 6,
  stormdrain: 8,
  lightningrod: 8,
  waterabsorb: 6,
  voltabsorb: 6,
  sapsipper: 6,
  dryskin: 6,
  innerfocus: 7,
  clearbody: 7,
  whitesmoke: 7,
  aromaveil: 7,
  friendguard: 8,
  shadowtag: 8,
  speedboost: 8,
  protean: 7,
  toughclaws: 8,
  sharpness: 8,
  strongjaw: 7,
  megalauncher: 7,
  punkrock: 7,
  supremeoverlord: 8,
  swiftswim: 6,
  chlorophyll: 6,
  sandrush: 6,
  slushrush: 6,
  sturdy: 6,
  naturalcure: 6,
  marvelscale: 6,
  flamebody: 6,
  static: 6,
  roughskin: 6,
  ironbarbs: 6,
  rockhead: 7,
  moldbreaker: 7,
  infiltrator: 6,
  serenegrace: 7,
  compoundeyes: 7,
  noguard: 7,
  skilllink: 6,
  contrary: 7,
  tintedlens: 7,
  sniper: 6,
  filter: 7,
  solidrock: 7,
  furcoat: 8,
  fluffy: 7,
  icescales: 8,
  purifyingsalt: 8,
  mirrorarmor: 7,
  guarddog: 7,
  oblivious: 6,
  owntempo: 6,
  scrappy: 7,
  stalwart: 7,
  propellertail: 7,
  pixilate: 8,
  aerilate: 8,
  refrigerate: 8,
  dragonize: 8,
  auraguard: 7,
  firemane: 8,
  megasol: 7,
  piercingdrill: 8,
  spicyspray: 7,
  eelevate: 8,
};

const PENALTY_ABILITIES = new Set([
  'truant', 'slowstart', 'defeatist', 'klutz', 'stall', 'commander', 'normalize',
]);

const STRATIFICATION_PRIORITY: readonly RoleTag[] = [
  'rain-setter',
  'sun-setter',
  'sand-setter',
  'snow-setter',
  'terrain-setter',
  'redirector',
  'trick-room',
  'tailwind',
  'intimidate',
  'fake-out',
  'mega',
];

function getBanlistSets(ruleset: ChampionsVgcRuleset): {
  bannedSpecies: Set<string>;
  bannedItems: Set<string>;
} {
  const dex = getChampionsDex();
  const fmtId = ruleset === 'regmc' ? 'gen9championsvgc2026regmc' : 'gen9championsvgc2026regmd';
  const fmt = dex.formats.get(fmtId);
  const bannedSpecies = new Set<string>();
  const bannedItems = new Set<string>();
  for (const entry of fmt?.banlist ?? []) {
    const id = toID(entry);
    const sp = dex.species.get(id);
    if (sp.exists && !sp.isNonstandard) bannedSpecies.add(sp.id);
    const it = dex.items.get(id);
    if (it.exists && !it.isNonstandard) bannedItems.add(it.id);
  }
  return {bannedSpecies, bannedItems};
}

function getCatalog(ruleset: ChampionsVgcRuleset = 'regmd'): Catalog {
  const cached = catalogCache.get(ruleset);
  if (cached) return cached;

  const dex = getChampionsDex();
  const learnsets = championsModData.Learnsets ?? {};
  const {bannedSpecies, bannedItems} = getBanlistSets(ruleset);

  // Index supported Mega Stones by base species ID
  const megasByBase = new Map<string, MegaOption[]>();
  const megaToBase = new Map<string, string>();
  const legalNonMegaItems = new Set<string>();

  for (const item of dex.items.all()) {
    if (!item.exists || item.isNonstandard) continue;
    if (bannedItems.has(item.id)) continue;
    const itemSpec = compileItemSpec(dex, item.id);
    if (!itemSpec.supported) continue;

    if (item.megaStone && typeof item.megaStone === 'object') {
      for (const [baseName, megaName] of Object.entries(item.megaStone)) {
        const baseSp = dex.species.get(baseName);
        const megaSp = dex.species.get(megaName);
        if (!baseSp.exists || baseSp.isNonstandard || !megaSp.exists || megaSp.isNonstandard) continue;
        if (bannedSpecies.has(baseSp.id) || bannedSpecies.has(megaSp.id)) continue;
        const megaAbName = megaSp.abilities?.[0] || '';
        if (megaAbName && !isAbilitySupported(megaAbName)) continue;
        const megaAbId = toID(megaAbName);
        const list = megasByBase.get(baseSp.id) ?? [];
        list.push({
          itemId: item.id,
          itemName: item.name,
          megaSpeciesId: megaSp.id,
          megaSpecies: megaSp,
          megaAbilityId: megaAbId,
          megaAbilityName: megaAbName,
        });
        megasByBase.set(baseSp.id, list);
        const famId = toID(baseSp.baseSpecies || baseSp.name);
        megaToBase.set(megaSp.id, famId);
      }
    } else if (!item.megaStone) {
      legalNonMegaItems.add(item.id);
    }
  }

  const entries: SpeciesEntry[] = [];
  const byId = new Map<string, SpeciesEntry>();
  const families = new Map<string, SpeciesEntry[]>();

  for (const sp of dex.species.all()) {
    if (!sp.exists || sp.isNonstandard) continue;
    if (sp.isMega || sp.battleOnly || sp.forme?.includes('Mega')) continue;
    if (bannedSpecies.has(sp.id)) continue;
    if (sp.tags?.includes('Restricted Legendary') || sp.tags?.includes('Mythical')) continue;
    // Exclude NFE species (no Eviolite in Champions)
    if (sp.evos?.some(evName => {
      const ev = dex.species.get(evName);
      return ev.exists && !ev.isNonstandard;
    })) {
      continue;
    }

    const rawLs = learnsets[sp.id]?.learnset;
    if (!rawLs) continue;

    const legalMoves: MoveEntry[] = [];
    const moveMap = new Map<string, MoveEntry>();
    for (const moveKey of Object.keys(rawLs)) {
      const mv: any = dex.moves.get(moveKey);
      if (!mv || !mv.exists || mv.isNonstandard || mv.isZ || mv.isMax) continue;
      if (!isMoveSupported(dex, mv.id).supported) continue;
      const flags = mv.flags || {};
      const entry: MoveEntry = {
        id: mv.id,
        name: mv.name,
        type: mv.type,
        category: mv.category,
        basePower: mv.basePower || 0,
        accuracy: mv.accuracy === true ? 100 : (mv.accuracy || 100),
        priority: mv.priority || 0,
        target: mv.target || 'normal',
        spread: mv.target === 'allAdjacentFoes' || mv.target === 'allAdjacent',
        contact: !!flags.contact,
        sound: !!flags.sound,
        slicing: !!flags.slicing,
        bite: !!flags.bite,
        punch: !!flags.punch,
        pulse: !!flags.pulse,
        recoil: Array.isArray(mv.recoil) || !!mv.hasCrashDamage,
        selfSwitch: !!mv.selfSwitch,
        hasSecondary: !!(mv.secondary || (Array.isArray(mv.secondaries) && mv.secondaries.length > 0)),
        selfStatDrop: !!(mv.self?.boosts && Object.values(mv.self.boosts).some(v => typeof v === 'number' && v < 0)),
        chargeMove: !!flags.charge,
      };
      legalMoves.push(entry);
      moveMap.set(entry.id, entry);
    }
    if (legalMoves.length < 4) continue;

    const abilities: {id: string; name: string}[] = [];
    for (const abName of Object.values(sp.abilities)) {
      if (!abName) continue;
      const ab = dex.abilities.get(abName);
      if (!ab.exists || !isAbilitySupported(ab.id)) continue;
      if (!abilities.some(x => x.id === ab.id)) {
        abilities.push({id: ab.id, name: ab.name});
      }
    }
    if (abilities.length === 0) continue;

    const familyId = toID(sp.baseSpecies || sp.name);
    megaToBase.set(sp.id, familyId);

    const megas = megasByBase.get(sp.id) ?? [];
    const roles = new Set<RoleTag>();
    const hasAb = (id: string) =>
      abilities.some(a => a.id === id) || megas.some(m => m.megaAbilityId === id);

    if (hasAb('drizzle')) roles.add('rain-setter');
    if (hasAb('drought')) roles.add('sun-setter');
    if (hasAb('sandstream')) roles.add('sand-setter');
    if (hasAb('snowwarning')) roles.add('snow-setter');
    if (
      hasAb('electricsurge') ||
      hasAb('grassysurge') ||
      hasAb('mistysurge') ||
      hasAb('psychicsurge')
    ) {
      roles.add('terrain-setter');
    }
    if (hasAb('intimidate')) roles.add('intimidate');
    if (
      hasAb('swiftswim') ||
      hasAb('chlorophyll') ||
      hasAb('sandrush') ||
      hasAb('slushrush') ||
      hasAb('solarpower') ||
      hasAb('sandforce')
    ) {
      roles.add('weather-abuser');
    }
    if (moveMap.has('followme') || moveMap.has('ragepowder')) roles.add('redirector');
    if (moveMap.has('trickroom')) roles.add('trick-room');
    if (moveMap.has('tailwind')) roles.add('tailwind');
    if (moveMap.has('fakeout')) roles.add('fake-out');
    if (PIVOT_MOVE_IDS.some(m => moveMap.has(m))) roles.add('pivot');
    if (moveMap.has('auroraveil') || (moveMap.has('reflect') && moveMap.has('lightscreen'))) {
      roles.add('screens');
    }
    if (megas.length > 0) roles.add('mega');

    const bs = sp.baseStats;
    const bst = bs.hp + bs.atk + bs.def + bs.spa + bs.spd + bs.spe;

    const entry: SpeciesEntry = {
      id: sp.id,
      name: sp.name,
      familyId,
      species: sp,
      types: sp.types,
      abilities,
      legalMoves,
      moveMap,
      megas,
      bst,
      roles,
    };
    entries.push(entry);
    byId.set(entry.id, entry);
    const famList = families.get(familyId) ?? [];
    famList.push(entry);
    families.set(familyId, famList);
  }

  const catalog: Catalog = {
    ruleset,
    entries,
    byId,
    families,
    megaToBase,
    bannedItems,
    legalNonMegaItems,
  };
  catalogCache.set(ruleset, catalog);
  return catalog;
}

// ============================================================================
// Stratified Deterministic Species-Level Train / Holdout Split
// ============================================================================

export function getSpeciesSplit(options: {
  seed?: number;
  ruleset?: ChampionsVgcRuleset;
} = {}): SpeciesSplit {
  const seed = options.seed ?? DEFAULT_SPLIT_SEED;
  const ruleset = options.ruleset ?? 'regmd';
  const cacheKey = `${ruleset}:${seed}`;
  const cached = splitCache.get(cacheKey);
  if (cached) return cached;

  const catalog = getCatalog(ruleset);
  const familyBuckets = new Map<string, string[]>();
  const allFamilyIds = [...catalog.families.keys()].sort();

  for (const fid of allFamilyIds) {
    const members = catalog.families.get(fid)!;
    const combinedRoles = new Set<RoleTag>();
    for (const m of members) {
      for (const r of m.roles) combinedRoles.add(r);
    }
    let primaryBucket = 'general';
    for (const tag of STRATIFICATION_PRIORITY) {
      if (combinedRoles.has(tag)) {
        primaryBucket = tag;
        break;
      }
    }
    const list = familyBuckets.get(primaryBucket) ?? [];
    list.push(fid);
    familyBuckets.set(primaryBucket, list);
  }

  const rng = new SeededRng(mixSeed(seed, ruleset === 'regmc' ? 2 : 1));
  const trainFamilies = new Set<string>();
  const holdoutFamilies = new Set<string>();

  for (const bucketKey of [...familyBuckets.keys()].sort()) {
    const list = familyBuckets.get(bucketKey)!.slice();
    rng.shuffle(list);
    // Guarantee ~20% holdout per stratum (and >= 1 whenever stratum has >= 2 families)
    const nHold = list.length >= 2 ? Math.max(1, Math.round(list.length * 0.2)) : 0;
    for (let i = 0; i < list.length; i++) {
      if (i < nHold) holdoutFamilies.add(list[i]);
      else trainFamilies.add(list[i]);
    }
  }

  const trainSpecies = new Set<string>();
  const holdoutSpecies = new Set<string>();
  let trainMegas = 0;
  let holdoutMegas = 0;

  for (const entry of catalog.entries) {
    if (holdoutFamilies.has(entry.familyId)) {
      holdoutSpecies.add(entry.id);
      for (const m of entry.megas) {
        holdoutSpecies.add(m.megaSpeciesId);
        holdoutMegas++;
      }
    } else {
      trainSpecies.add(entry.id);
      for (const m of entry.megas) {
        trainSpecies.add(m.megaSpeciesId);
        trainMegas++;
      }
    }
  }

  const split: SpeciesSplit = {
    seed,
    ruleset,
    trainFamilies,
    holdoutFamilies,
    trainSpecies,
    holdoutSpecies,
    megaToBase: catalog.megaToBase,
    stats: {
      totalFamilies: allFamilyIds.length,
      trainFamilies: trainFamilies.size,
      holdoutFamilies: holdoutFamilies.size,
      trainSpecies: trainSpecies.size,
      holdoutSpecies: holdoutSpecies.size,
      trainMegas,
      holdoutMegas,
    },
  };
  splitCache.set(cacheKey, split);
  return split;
}

// ============================================================================
// Programmatic VGC Doubles Set & Team Builder
// ============================================================================

type MonBuildRole =
  | 'tailwind-setter'
  | 'tr-setter'
  | 'sun-setter'
  | 'rain-setter'
  | 'sand-setter'
  | 'snow-setter'
  | 'terrain-setter'
  | 'redirector'
  | 'intimidate-pivot'
  | 'fakeout-support'
  | 'screens-support'
  | 'mega-sweeper'
  | 'tr-attacker'
  | 'weather-attacker'
  | 'sweeper'
  | 'bulky-attacker';

interface ArchetypeBlueprint {
  roles: readonly [MonBuildRole, MonBuildRole, MonBuildRole, MonBuildRole];
  megaChance: number;
}

const ARCHETYPE_BLUEPRINTS: Record<VgcArchetype, ArchetypeBlueprint> = {
  tailwind: {
    roles: ['tailwind-setter', 'fakeout-support', 'mega-sweeper', 'sweeper'],
    megaChance: 0.85,
  },
  'trick-room': {
    roles: ['tr-setter', 'redirector', 'tr-attacker', 'bulky-attacker'],
    megaChance: 0.7,
  },
  sun: {
    roles: ['sun-setter', 'weather-attacker', 'tailwind-setter', 'mega-sweeper'],
    megaChance: 0.8,
  },
  rain: {
    roles: ['rain-setter', 'weather-attacker', 'fakeout-support', 'bulky-attacker'],
    megaChance: 0.75,
  },
  sand: {
    roles: ['sand-setter', 'weather-attacker', 'intimidate-pivot', 'mega-sweeper'],
    megaChance: 0.8,
  },
  snow: {
    roles: ['snow-setter', 'screens-support', 'weather-attacker', 'bulky-attacker'],
    megaChance: 0.75,
  },
  terrain: {
    roles: ['terrain-setter', 'intimidate-pivot', 'mega-sweeper', 'sweeper'],
    megaChance: 0.85,
  },
  'intimidate-pivot': {
    roles: ['intimidate-pivot', 'redirector', 'mega-sweeper', 'bulky-attacker'],
    megaChance: 0.8,
  },
  'bulky-offense': {
    roles: ['mega-sweeper', 'intimidate-pivot', 'fakeout-support', 'bulky-attacker'],
    megaChance: 0.85,
  },
};

function selectTeamSpeciesForRole(
  candidates: readonly SpeciesEntry[],
  role: MonBuildRole,
  archetype: VgcArchetype,
  wantMega: boolean,
  rng: SeededRng
): {entry: SpeciesEntry; mega: MegaOption | null} {
  const scored: {item: {entry: SpeciesEntry; mega: MegaOption | null}; weight: number}[] = [];

  for (const entry of candidates) {
    const bs = entry.species.baseStats;
    const hasMega = entry.megas.length > 0;
    if (wantMega && !hasMega) continue;

    let w = 0;
    const hasAb = (id: string) =>
      entry.abilities.some(a => a.id === id) ||
      (wantMega && entry.megas.some(m => m.megaAbilityId === id));

    switch (role) {
      case 'tailwind-setter':
        if (entry.moveMap.has('tailwind')) w = hasAb('prankster') ? 45 : entry.bst >= 460 ? 22 : 10;
        break;
      case 'tr-setter':
        if (entry.moveMap.has('trickroom')) w = entry.bst >= 460 ? 28 : 14;
        break;
      case 'sun-setter':
        if (hasAb('drought')) w = 80;
        else if (entry.moveMap.has('sunnyday') && hasAb('prankster')) w = 25;
        else if (entry.moveMap.has('sunnyday') && entry.types.includes('Fire')) w = 6;
        break;
      case 'rain-setter':
        if (hasAb('drizzle')) w = 80;
        else if (entry.moveMap.has('raindance') && hasAb('prankster')) w = 25;
        else if (entry.moveMap.has('raindance') && entry.types.includes('Water')) w = 6;
        break;
      case 'sand-setter':
        if (hasAb('sandstream')) w = 80;
        else if (entry.moveMap.has('sandstorm') && entry.types.some(t => t === 'Rock' || t === 'Ground')) w = 6;
        break;
      case 'snow-setter':
        if (hasAb('snowwarning')) w = 80;
        else if (entry.moveMap.has('snowscape') && entry.types.includes('Ice')) w = 8;
        break;
      case 'terrain-setter':
        if (
          hasAb('electricsurge') ||
          hasAb('grassysurge') ||
          hasAb('mistysurge') ||
          hasAb('psychicsurge')
        ) {
          w = 80;
        }
        break;
      case 'redirector':
        if (entry.roles.has('redirector')) w = 60;
        break;
      case 'intimidate-pivot':
        if (hasAb('intimidate') && (entry.moveMap.has('fakeout') || entry.roles.has('pivot'))) w = 55;
        else if (hasAb('intimidate')) w = 32;
        else if (entry.roles.has('pivot')) w = 12;
        break;
      case 'fakeout-support':
        if (entry.moveMap.has('fakeout')) w = entry.bst >= 460 ? 30 : 18;
        else if (entry.moveMap.has('icywind') || entry.moveMap.has('electroweb')) w = 6;
        break;
      case 'screens-support':
        if (entry.moveMap.has('auroraveil') || (entry.moveMap.has('reflect') && entry.moveMap.has('lightscreen'))) {
          w = hasAb('prankster') || hasAb('snowwarning') ? 50 : 20;
        }
        break;
      case 'mega-sweeper':
        if (hasMega) w = entry.bst >= 470 ? 25 : 14;
        break;
      case 'tr-attacker':
        if (bs.spe <= 65 && Math.max(bs.atk, bs.spa) >= 95) w = 32;
        else if (bs.spe <= 80 && Math.max(bs.atk, bs.spa) >= 100) w = 12;
        break;
      case 'weather-attacker':
        if (archetype === 'sun' && (hasAb('chlorophyll') || hasAb('solarpower') || entry.types.includes('Fire'))) w = 35;
        else if (archetype === 'rain' && (hasAb('swiftswim') || hasAb('dryskin') || entry.types.includes('Water'))) w = 35;
        else if (archetype === 'sand' && (hasAb('sandrush') || hasAb('sandforce') || entry.types.some(t => t === 'Rock' || t === 'Ground' || t === 'Steel'))) w = 28;
        else if (archetype === 'snow' && (hasAb('slushrush') || hasAb('icebody') || entry.types.includes('Ice'))) w = 30;
        break;
      case 'sweeper':
        if (bs.spe >= 85 && Math.max(bs.atk, bs.spa) >= 95) w = 24;
        else if (entry.bst >= 480) w = 10;
        break;
      case 'bulky-attacker':
        if (bs.hp + bs.def + bs.spd >= 240 && Math.max(bs.atk, bs.spa) >= 90) w = 24;
        else if (entry.bst >= 470) w = 10;
        break;
    }

    if (w > 0) {
      let chosenMega: MegaOption | null = null;
      if (wantMega && hasMega) {
        // Prefer archetype-matching Mega when applicable (e.g. Charizard-Y in Sun, Tyranitar in Sand)
        const matchingMegas = entry.megas.filter(m =>
          (archetype === 'sun' && m.megaAbilityId === 'drought') ||
          (archetype === 'sand' && m.megaAbilityId === 'sandstream') ||
          (archetype === 'snow' && m.megaAbilityId === 'snowwarning') ||
          (archetype === 'terrain' && m.megaAbilityId.endsWith('surge')) ||
          (archetype === 'intimidate-pivot' && m.megaAbilityId === 'intimidate')
        );
        chosenMega = matchingMegas.length > 0 ? rng.pick(matchingMegas) : rng.pick(entry.megas);
      }
      scored.push({item: {entry, mega: chosenMega}, weight: w});
    }
  }

  if (scored.length > 0) {
    return rng.pickWeighted(scored);
  }
  // Fallback: pick any candidate (respecting wantMega if available)
  const megaPool = wantMega ? candidates.filter(c => c.megas.length > 0) : [];
  const fallbackPool = megaPool.length > 0 ? megaPool : candidates;
  const entry = rng.pick(fallbackPool);
  const mega = wantMega && entry.megas.length > 0 ? rng.pick(entry.megas) : null;
  return {entry, mega};
}

function chooseAbility(
  entry: SpeciesEntry,
  role: MonBuildRole,
  archetype: VgcArchetype,
  hasDondozoOnTeam: boolean,
  rng: SeededRng
): {id: string; name: string} {
  const weighted = entry.abilities.map(ab => {
    let w = HIGH_VALUE_ABILITIES[ab.id] ?? 3;
    if (PENALTY_ABILITIES.has(ab.id)) w = 0.25;
    if (ab.id === 'commander' && !hasDondozoOnTeam) w = 0.1;
    if (role === 'sun-setter' && ab.id === 'drought') w = 100;
    if (role === 'rain-setter' && ab.id === 'drizzle') w = 100;
    if (role === 'sand-setter' && ab.id === 'sandstream') w = 100;
    if (role === 'snow-setter' && ab.id === 'snowwarning') w = 100;
    if (role === 'terrain-setter' && ab.id.endsWith('surge')) w = 100;
    if (role === 'intimidate-pivot' && ab.id === 'intimidate') w = 100;
    if (archetype === 'sun' && (ab.id === 'chlorophyll' || ab.id === 'solarpower')) w = 40;
    if (archetype === 'rain' && (ab.id === 'swiftswim' || ab.id === 'dryskin')) w = 40;
    if (archetype === 'sand' && (ab.id === 'sandrush' || ab.id === 'sandforce')) w = 40;
    if (archetype === 'snow' && (ab.id === 'slushrush' || ab.id === 'icebody')) w = 40;
    return {item: ab, weight: w};
  });
  return rng.pickWeighted(weighted);
}

function estimateEffectiveOffenseProfile(
  entry: SpeciesEntry,
  mega: MegaOption | null,
  abilityId: string
): {
  preferPhysical: boolean;
  preferSpecial: boolean;
  effStats: {hp: number; atk: number; def: number; spa: number; spd: number; spe: number};
  effTypes: readonly string[];
  effAbilityId: string;
} {
  const sp = mega ? mega.megaSpecies : entry.species;
  const effAbilityId = mega ? mega.megaAbilityId : abilityId;
  const effStats = sp.baseStats;
  const atkMult = effAbilityId === 'hugepower' || effAbilityId === 'purepower' ? 2 : 1;
  const phys = effStats.atk * atkMult;
  const spec = effStats.spa;
  const preferPhysical = phys >= spec * 0.92;
  const preferSpecial = spec >= phys * 0.92;
  return {
    preferPhysical,
    preferSpecial,
    effStats,
    effTypes: sp.types,
    effAbilityId,
  };
}

function scoreAttackMove(
  mv: MoveEntry,
  effTypes: readonly string[],
  effAbilityId: string,
  preferPhysical: boolean,
  preferSpecial: boolean,
  archetype: VgcArchetype,
  isTrickRoom: boolean
): number {
  if (mv.category === 'Status') return -1;
  if (LOW_UTILITY_MOVES.has(mv.id)) return -1;
  if (mv.chargeMove) return 2;

  let power = mv.basePower;
  if (power <= 0) {
    // Fixed/variable power staples like Seismic Toss / Night Shade / Low Kick / Heavy Slam / Electro Ball
    if (mv.id === 'lowkick' || mv.id === 'grassknot' || mv.id === 'heavyslam' || mv.id === 'heatcrash') power = 80;
    else if (mv.id === 'gyroball' && isTrickRoom) power = 95;
    else if (mv.id === 'eruption' || mv.id === 'waterspout' || mv.id === 'dragonenergy') power = 130;
    else return 5;
  }

  let catMult = 1;
  if (mv.category === 'Physical') {
    catMult = preferPhysical ? 1.25 : 0.45;
  } else {
    catMult = preferSpecial ? 1.25 : 0.45;
  }

  let effType = mv.type;
  if (effType === 'Normal') {
    if (effAbilityId === 'pixilate') { effType = 'Fairy'; power *= 1.2; }
    else if (effAbilityId === 'aerilate') { effType = 'Flying'; power *= 1.2; }
    else if (effAbilityId === 'refrigerate') { effType = 'Ice'; power *= 1.2; }
    else if (effAbilityId === 'dragonize') { effType = 'Dragon'; power *= 1.2; }
  }
  if (mv.sound && effAbilityId === 'liquidvoice') effType = 'Water';

  const isStab = effTypes.includes(effType);
  const stabMult = isStab ? (effAbilityId === 'adaptability' ? 1.85 : 1.5) : 1.0;

  let abMult = 1.0;
  if (effAbilityId === 'technician' && power <= 60) abMult *= 1.5;
  if (effAbilityId === 'sheerforce' && mv.hasSecondary) abMult *= 1.3;
  if (effAbilityId === 'toughclaws' && mv.contact) abMult *= 1.3;
  if (effAbilityId === 'sharpness' && mv.slicing) abMult *= 1.5;
  if (effAbilityId === 'strongjaw' && mv.bite) abMult *= 1.5;
  if (effAbilityId === 'ironfist' && mv.punch) abMult *= 1.2;
  if (effAbilityId === 'megalauncher' && mv.pulse) abMult *= 1.5;
  if (effAbilityId === 'punkrock' && mv.sound) abMult *= 1.3;
  if (effAbilityId === 'reckless' && mv.recoil) abMult *= 1.2;

  const accMult = Math.min(100, mv.accuracy) / 100;
  let bonus = 1.0;
  if (mv.spread) bonus *= 1.12; // VGC spread moves (Dazzling Gleam, Heat Wave, Rock Slide, etc.)
  if (mv.priority > 0) bonus *= 1.15;
  if (mv.selfSwitch) bonus *= 1.12;
  if (mv.recoil) bonus *= 0.92;
  if (mv.selfStatDrop) bonus *= 0.94;
  if (archetype === 'rain' && (mv.id === 'thunder' || mv.id === 'hurricane' || effType === 'Water')) bonus *= 1.2;
  if (archetype === 'sun' && effType === 'Fire') bonus *= 1.2;
  if (archetype === 'snow' && mv.id === 'blizzard') bonus *= 1.25;
  if (archetype === 'terrain' && (mv.id === 'expandingforce' || mv.id === 'grassyglide' || mv.id === 'risingvoltage')) bonus *= 1.25;

  // Slightly penalize allAdjacent Earthquake/Surf unless strong STAB
  if (mv.target === 'allAdjacent' && !isStab) bonus *= 0.78;

  return power * catMult * stabMult * abMult * accMult * accMult * bonus;
}

function chooseMovesAndItem(
  entry: SpeciesEntry,
  mega: MegaOption | null,
  abilityId: string,
  role: MonBuildRole,
  archetype: VgcArchetype,
  teamTerrain: 'electric' | 'grassy' | 'misty' | 'psychic' | '',
  usedItems: Set<string>,
  catalog: Catalog,
  rng: SeededRng
): {moves: string[]; item: string; hasStatusMove: boolean} {
  const isTrickRoom = archetype === 'trick-room' || role === 'tr-setter' || role === 'tr-attacker';
  const profile = estimateEffectiveOffenseProfile(entry, mega, abilityId);

  const picked: MoveEntry[] = [];
  const pickedIds = new Set<string>();
  const addMove = (mv: MoveEntry | undefined): boolean => {
    if (!mv || pickedIds.has(mv.id) || picked.length >= 4) return false;
    picked.push(mv);
    pickedIds.add(mv.id);
    return true;
  };

  // 1. Core role move(s)
  if (role === 'redirector') {
    for (const id of REDIRECT_MOVE_IDS) {
      if (addMove(entry.moveMap.get(id))) break;
    }
  } else if (role === 'tr-setter') {
    addMove(entry.moveMap.get('trickroom'));
  } else if (role === 'tailwind-setter') {
    addMove(entry.moveMap.get('tailwind'));
  } else if (role === 'screens-support') {
    if (archetype === 'snow' && entry.moveMap.has('auroraveil')) {
      addMove(entry.moveMap.get('auroraveil'));
    } else {
      addMove(entry.moveMap.get('reflect'));
      addMove(entry.moveMap.get('lightscreen'));
    }
  } else if (role === 'sun-setter' && abilityId !== 'drought' && mega?.megaAbilityId !== 'drought') {
    addMove(entry.moveMap.get('sunnyday'));
  } else if (role === 'rain-setter' && abilityId !== 'drizzle') {
    addMove(entry.moveMap.get('raindance'));
  } else if (role === 'sand-setter' && abilityId !== 'sandstream' && mega?.megaAbilityId !== 'sandstream') {
    addMove(entry.moveMap.get('sandstorm'));
  } else if (role === 'snow-setter' && abilityId !== 'snowwarning' && mega?.megaAbilityId !== 'snowwarning') {
    addMove(entry.moveMap.get('snowscape'));
  } else if (role === 'fakeout-support' || role === 'intimidate-pivot') {
    addMove(entry.moveMap.get('fakeout'));
    if (picked.length < 2) {
      for (const id of PIVOT_MOVE_IDS) {
        if (addMove(entry.moveMap.get(id))) break;
      }
    }
  }

  // Opportunistic Fake Out on any non-redirecting support/sweeper ~55% of the time
  if (!pickedIds.has('fakeout') && entry.moveMap.has('fakeout') && rng.chance(0.55)) {
    addMove(entry.moveMap.get('fakeout'));
  }

  // Decide temporarily if this non-mega mon might wear Choice/Assault Vest (needs 4 attacking moves)
  const isSupportRole =
    role === 'redirector' ||
    role === 'tr-setter' ||
    role === 'tailwind-setter' ||
    role === 'screens-support' ||
    role === 'fakeout-support';
  const wantsFourAttacks =
    !mega &&
    !isSupportRole &&
    picked.every(m => m.category !== 'Status') &&
    rng.chance(0.28);

  // 2. Primary & Secondary STABs
  const scoredAttacks = entry.legalMoves
    .filter(m => m.category !== 'Status')
    .map(m => ({
      move: m,
      score: scoreAttackMove(
        m,
        profile.effTypes,
        profile.effAbilityId,
        profile.preferPhysical,
        profile.preferSpecial,
        archetype,
        isTrickRoom
      ),
    }))
    .filter(x => x.score > 0)
    .sort((a, b) => b.score - a.score);

  const stabAttacks = scoredAttacks.filter(x => profile.effTypes.includes(x.move.type));
  if (stabAttacks.length > 0) {
    // Pick among top 2 STABs of primary type for variety
    const topPrimary = stabAttacks.slice(0, Math.min(2, stabAttacks.length));
    addMove(rng.pick(topPrimary).move);
    if (profile.effTypes.length > 1 && picked.length < 3) {
      const otherType = profile.effTypes.find(t => t !== picked[picked.length - 1]?.type);
      const secondStab = stabAttacks.find(x => x.move.type === otherType && !pickedIds.has(x.move.id));
      if (secondStab) addMove(secondStab.move);
    }
  }

  // 3. Support / Speed Control / Setup / Disruption slot (if not going 4-attack Choice/AV)
  if (!wantsFourAttacks && picked.length < 3) {
    const utilityCandidates: {item: MoveEntry; weight: number}[] = [];
    for (const id of [...SPEED_CONTROL_SUPPORT_IDS, ...DISRUPTION_MOVE_IDS, ...PIVOT_MOVE_IDS, ...SCREEN_MOVE_IDS]) {
      const mv = entry.moveMap.get(id);
      if (!mv || pickedIds.has(mv.id)) continue;
      if (id === 'trickroom' && !isTrickRoom) continue;
      let w = 4;
      if (id === 'tailwind' || id === 'icywind' || id === 'electroweb') w = 8;
      if (id === 'partingshot' || id === 'uturn' || id === 'voltswitch' || id === 'flipturn') w = 8;
      if (id === 'willowisp' || id === 'thunderwave' || id === 'taunt' || id === 'encore' || id === 'helpinghand') w = 7;
      if (id === 'wideguard' || id === 'quickguard' || id === 'pollenpuff' || id === 'snarl') w = 6;
      if (id === 'auroraveil' && archetype !== 'snow') w = 0.5;
      utilityCandidates.push({item: mv, weight: w});
    }
    if (!isSupportRole && rng.chance(0.45)) {
      for (const id of SETUP_MOVE_IDS) {
        const mv = entry.moveMap.get(id);
        if (!mv || pickedIds.has(mv.id)) continue;
        const isPhysSetup = id === 'swordsdance' || id === 'dragondance' || id === 'bulkup';
        const isSpecSetup = id === 'nastyplot' || id === 'calmmind' || id === 'quiverdance';
        if ((isPhysSetup && !profile.preferPhysical) || (isSpecSetup && !profile.preferSpecial)) continue;
        utilityCandidates.push({item: mv, weight: 8});
      }
    }
    if (utilityCandidates.length > 0 && (isSupportRole || rng.chance(0.6))) {
      addMove(rng.pickWeighted(utilityCandidates));
    }
  }

  // 4. Protect (unless wantsFourAttacks or rare 15% non-protect aggressive mon)
  if (!wantsFourAttacks && picked.length < 4 && rng.chance(0.85)) {
    const protChoices = PROTECT_MOVE_IDS.map(id => entry.moveMap.get(id)).filter((m): m is MoveEntry => !!m && !pickedIds.has(m.id));
    if (protChoices.length > 0) {
      // Prefer signature shields (King's Shield / Spiky Shield / Baneful Bunker) or Protect
      const sig = protChoices.find(m => m.id !== 'protect' && m.id !== 'detect');
      addMove(sig && rng.chance(0.7) ? sig : protChoices[0]);
    }
  }

  // 5. Fill remaining slots up to 4 with top coverage/STAB moves (diverse types)
  for (const cand of scoredAttacks) {
    if (picked.length >= 4) break;
    if (pickedIds.has(cand.move.id)) continue;
    // Prefer distinct attacking types first
    if (picked.some(p => p.type === cand.move.type && p.category !== 'Status') && picked.length < 3) continue;
    addMove(cand.move);
  }
  for (const cand of scoredAttacks) {
    if (picked.length >= 4) break;
    addMove(cand.move);
  }
  for (const mv of entry.legalMoves) {
    if (picked.length >= 4) break;
    if (!LOW_UTILITY_MOVES.has(mv.id)) addMove(mv);
  }
  for (const mv of entry.legalMoves) {
    if (picked.length >= 4) break;
    addMove(mv);
  }

  const hasStatusMove = picked.some(m => m.category === 'Status');

  // Choose Item (Item Clause compliant, max 1 Mega Stone enforced by caller)
  let item = '';
  if (mega) {
    item = mega.itemName;
  } else {
    const dex = getChampionsDex();
    const candidates: {id: string; weight: number}[] = [];
    const pushItem = (id: string, weight: number) => {
      if (!catalog.legalNonMegaItems.has(id) || usedItems.has(id)) return;
      candidates.push({id, weight});
    };

    if (!hasStatusMove) {
      if (profile.effStats.def + profile.effStats.spd >= 150) pushItem('assaultvest', 16);
      if (profile.preferPhysical) pushItem('choiceband', 10);
      if (profile.preferSpecial) pushItem('choicespecs', 10);
      if (!isTrickRoom && profile.effStats.spe >= 75) pushItem('choicescarf', 12);
    }

    if (role === 'screens-support') pushItem('lightclay', 25);
    if (role === 'sun-setter' && abilityId === 'drought') pushItem('heatrock', 12);
    if (role === 'rain-setter' && abilityId === 'drizzle') pushItem('damprock', 12);
    if (role === 'sand-setter' && abilityId === 'sandstream') pushItem('smoothrock', 10);
    if (role === 'snow-setter' && abilityId === 'snowwarning') pushItem('icyrock', 10);
    if (role === 'terrain-setter') pushItem('terrainextender', 14);
    if (teamTerrain === 'electric') pushItem('electricseed', 10);
    if (teamTerrain === 'grassy') pushItem('grassyseed', 10);
    if (teamTerrain === 'misty') pushItem('mistyseed', 10);
    if (teamTerrain === 'psychic') pushItem('psychicseed', 10);

    if (abilityId === 'guts' || abilityId === 'flareboost') pushItem('flameorb', 25);
    if (abilityId === 'poisonheal' || abilityId === 'toxicboost') pushItem('toxicorb', 25);
    if (picked.some(m => m.selfStatDrop)) pushItem('whiteherb', 12);

    // Universal VGC staples
    pushItem('focussash', isSupportRole || profile.effStats.hp + profile.effStats.def < 150 ? 18 : 10);
    pushItem('sitrusberry', 18);
    pushItem('leftovers', 14);
    pushItem('lifeorb', !isSupportRole ? 16 : 2);
    pushItem('rockyhelmet', isSupportRole ? 16 : 6);
    pushItem('mentalherb', role === 'tr-setter' || role === 'redirector' || role === 'tailwind-setter' ? 18 : 4);
    pushItem('safetygoggles', 10);
    pushItem('lumberry', 10);
    pushItem('weaknesspolicy', role === 'bulky-attacker' || role === 'tr-attacker' ? 10 : 3);
    pushItem('mirrorherb', 6);
    pushItem('expertbelt', !isSupportRole ? 8 : 2);
    pushItem('ejectbutton', role === 'intimidate-pivot' ? 9 : 3);
    pushItem('redcard', 4);
    pushItem('widelens', picked.some(m => m.accuracy < 95 && m.category !== 'Status') ? 10 : 2);
    if (profile.preferPhysical) pushItem('muscleband', 6);
    if (profile.preferSpecial) pushItem('wiseglasses', 6);
    for (const rBerry of ['occaberry', 'yacheberry', 'chopleberry', 'shucaberry', 'babiriberry', 'wacanberry', 'roseliberry']) {
      pushItem(rBerry, 4);
    }

    if (candidates.length > 0) {
      const chosenId = rng.pickWeighted(candidates.map(c => ({item: c.id, weight: c.weight})));
      usedItems.add(chosenId);
      item = dex.items.get(chosenId).name;
    } else {
      const avail = [...catalog.legalNonMegaItems].filter(id =>
        !usedItems.has(id) && (!hasStatusMove || (id !== 'assaultvest' && !id.startsWith('choice')))
      );
      if (avail.length > 0) {
        const chosenId = rng.pick(avail);
        usedItems.add(chosenId);
        item = dex.items.get(chosenId).name;
      }
    }
  }

  return {
    moves: picked.map(m => m.name),
    item,
    hasStatusMove,
  };
}

function chooseNatureAndSpread(
  entry: SpeciesEntry,
  mega: MegaOption | null,
  abilityId: string,
  role: MonBuildRole,
  archetype: VgcArchetype,
  rng: SeededRng
): {nature: string; evs: ChampionsStatSpread; ivs: ChampionsStatSpread} {
  const profile = estimateEffectiveOffenseProfile(entry, mega, abilityId);
  const isTrickRoom = role === 'tr-setter' || role === 'tr-attacker' || (archetype === 'trick-room' && profile.effStats.spe <= 70);
  const isSupport =
    role === 'redirector' ||
    role === 'tr-setter' ||
    role === 'tailwind-setter' ||
    role === 'screens-support' ||
    role === 'intimidate-pivot' ||
    role === 'fakeout-support';

  // Total Champions Stat Points = 66, max 32 per stat
  if (isTrickRoom) {
    if (role === 'tr-setter' && Math.max(profile.effStats.atk, profile.effStats.spa) < 100) {
      const nature = profile.effStats.def <= profile.effStats.spd ? 'Relaxed' : 'Sassy';
      return {
        nature,
        evs: {hp: 32, atk: 0, def: 18, spa: 0, spd: 16, spe: 0},
        ivs: FULL_IVS,
      };
    }
    const nature = profile.preferPhysical ? 'Brave' : 'Quiet';
    return {
      nature,
      evs: profile.preferPhysical
        ? {hp: 32, atk: 32, def: 2, spa: 0, spd: 0, spe: 0}
        : {hp: 32, atk: 0, def: 2, spa: 32, spd: 0, spe: 0},
      ivs: FULL_IVS,
    };
  }

  if (isSupport && Math.max(profile.effStats.atk, profile.effStats.spa) < 105) {
    const fastSupport = profile.effStats.spe >= 90 || role === 'tailwind-setter';
    if (fastSupport) {
      const nature = profile.preferPhysical ? 'Jolly' : 'Timid';
      return {
        nature,
        evs: {hp: 32, atk: 0, def: 2, spa: 0, spd: 0, spe: 32},
        ivs: FULL_IVS,
      };
    }
    const nature = profile.effStats.def <= profile.effStats.spd ? 'Impish' : 'Careful';
    return {
      nature,
      evs: {hp: 32, atk: 0, def: 18, spa: 0, spd: 16, spe: 0},
      ivs: FULL_IVS,
    };
  }

  if (role === 'bulky-attacker' || profile.effStats.spe < 70) {
    const nature = profile.preferPhysical ? 'Adamant' : 'Modest';
    const speSp = rng.pick([0, 4, 8]);
    const hpSp = 28 - Math.floor(speSp / 2);
    const bulkSp = 66 - 32 - hpSp - speSp;
    return {
      nature,
      evs: profile.preferPhysical
        ? {hp: hpSp, atk: 32, def: Math.floor(bulkSp / 2), spa: 0, spd: Math.ceil(bulkSp / 2), spe: speSp}
        : {hp: hpSp, atk: 0, def: Math.floor(bulkSp / 2), spa: 32, spd: Math.ceil(bulkSp / 2), spe: speSp},
      ivs: FULL_IVS,
    };
  }

  // Fast / balanced sweeper
  const boostSpeed = profile.effStats.spe >= 85 && rng.chance(0.55);
  if (profile.preferPhysical) {
    return {
      nature: boostSpeed ? 'Jolly' : 'Adamant',
      evs: {hp: 2, atk: 32, def: 0, spa: 0, spd: 0, spe: 32},
      ivs: FULL_IVS,
    };
  }
  return {
    nature: boostSpeed ? 'Timid' : 'Modest',
    evs: {hp: 2, atk: 0, def: 0, spa: 32, spd: 0, spe: 32},
    ivs: FULL_IVS,
  };
}

function getEligibleEntriesForSplit(
  split: DataSplit,
  splitSeed: number,
  ruleset: ChampionsVgcRuleset
): {catalog: Catalog; entries: SpeciesEntry[]} {
  const catalog = getCatalog(ruleset);
  const splitInfo = getSpeciesSplit({seed: splitSeed, ruleset});
  const allowedFamilies = split === 'train' ? splitInfo.trainFamilies : splitInfo.holdoutFamilies;
  const entries = catalog.entries.filter(e => allowedFamilies.has(e.familyId));
  return {catalog, entries};
}

export function generateSyntheticTeam(options: GenerateSyntheticTeamOptions): GeneratedTeam {
  const splitSeed = options.splitSeed ?? DEFAULT_SPLIT_SEED;
  const ruleset = options.ruleset ?? 'regmd';
  const allowMega = options.allowMega ?? true;
  const rng = new SeededRng(mixSeed(options.seed, options.split === 'train' ? 11 : 29));
  const archetype = options.archetype ?? rng.pick(VGC_ARCHETYPES);
  const blueprint = ARCHETYPE_BLUEPRINTS[archetype];

  const {catalog, entries} = getEligibleEntriesForSplit(options.split, splitSeed, ruleset);
  const useMega = allowMega && rng.chance(blueprint.megaChance);

  // Pick which slot gets the single allowed Mega Evolution
  let megaSlot = -1;
  if (useMega) {
    const preferredMegaSlot = blueprint.roles.findIndex(r => r === 'mega-sweeper');
    if (preferredMegaSlot >= 0) {
      megaSlot = preferredMegaSlot;
    } else {
      const eligibleRoleSlots = blueprint.roles
        .map((r, i) => ({r, i}))
        .filter(x => x.r === 'sweeper' || x.r === 'bulky-attacker' || x.r === 'tr-attacker' || x.r === 'weather-attacker');
      megaSlot = eligibleRoleSlots.length > 0 ? rng.pick(eligibleRoleSlots).i : 3;
    }
  }

  const usedFamilies = new Set<string>();
  const usedItems = new Set<string>();
  const picks: {entry: SpeciesEntry; mega: MegaOption | null; role: MonBuildRole}[] = [];

  for (let i = 0; i < 4; i++) {
    const role = blueprint.roles[i];
    const available = entries.filter(e => !usedFamilies.has(e.familyId));
    const wantMega = i === megaSlot;
    const pick = selectTeamSpeciesForRole(available, role, archetype, wantMega, rng);
    usedFamilies.add(pick.entry.familyId);
    picks.push({entry: pick.entry, mega: pick.mega, role});
  }

  const hasDondozo = picks.some(p => p.entry.id === 'dondozo');
  // Detect team terrain setter so allies can synergize with Terrain Seeds
  let teamTerrain: 'electric' | 'grassy' | 'misty' | 'psychic' | '' = '';
  const chosenAbilities = picks.map(p => chooseAbility(p.entry, p.role, archetype, hasDondozo, rng));
  for (let i = 0; i < picks.length; i++) {
    const abId = picks[i].mega ? picks[i].mega!.megaAbilityId : chosenAbilities[i].id;
    if (abId === 'electricsurge') teamTerrain = 'electric';
    else if (abId === 'grassysurge') teamTerrain = 'grassy';
    else if (abId === 'mistysurge') teamTerrain = 'misty';
    else if (abId === 'psychicsurge') teamTerrain = 'psychic';
  }

  const built: {set: ChampionsPokemonSet; speciesId: string; baseSpeciesId: string}[] = [];
  let megaSpeciesId: string | null = null;

  for (let i = 0; i < picks.length; i++) {
    const {entry, mega, role} = picks[i];
    const ab = chosenAbilities[i];
    const {moves, item} = chooseMovesAndItem(
      entry,
      mega,
      ab.id,
      role,
      archetype,
      teamTerrain,
      usedItems,
      catalog,
      rng
    );
    const {nature, evs, ivs} = chooseNatureAndSpread(entry, mega, ab.id, role, archetype, rng);
    if (mega) megaSpeciesId = mega.megaSpeciesId;

    const genderRatio = entry.species.gender;
    const gender: '' | 'M' | 'F' =
      genderRatio === 'M' || genderRatio === 'F' ? genderRatio : '';

    built.push({
      set: {
        name: entry.name,
        species: entry.name,
        item,
        ability: ab.name,
        moves,
        nature,
        gender,
        evs,
        ivs,
        level: 50,
      },
      speciesId: entry.id,
      baseSpeciesId: entry.familyId,
    });
  }

  // Shuffle team order so any pair of roles (including Mega Evolution) can appear as leads vs bench
  rng.shuffle(built);

  return {
    archetype,
    sets: built.map(b => b.set),
    speciesIds: built.map(b => b.speciesId),
    baseSpeciesIds: built.map(b => b.baseSpeciesId),
    megaSpeciesId,
  };
}

export function generateSyntheticMatchup(options: GenerateSyntheticMatchupOptions): SyntheticMatchup {
  const splitSeed = options.splitSeed ?? DEFAULT_SPLIT_SEED;
  const ruleset = options.ruleset ?? 'regmd';
  const rng = new SeededRng(options.seed);

  for (let attempt = 0; attempt < 8; attempt++) {
    const s1 = mixSeed(options.seed, 101, attempt);
    const s2 = mixSeed(options.seed, 202, attempt);
    const seedInt = Math.abs(options.seed | 0);
    const p1Arch = options.p1Archetype ?? VGC_ARCHETYPES[(seedInt + attempt) % VGC_ARCHETYPES.length];
    const p2Arch =
      options.p2Archetype ??
      VGC_ARCHETYPES[(Math.floor(seedInt / VGC_ARCHETYPES.length) + attempt * 3 + 1) % VGC_ARCHETYPES.length];

    const p1 = generateSyntheticTeam({
      split: options.split,
      seed: s1,
      splitSeed,
      archetype: p1Arch,
      ruleset,
    });
    const p2 = generateSyntheticTeam({
      split: options.split,
      seed: s2,
      splitSeed,
      archetype: p2Arch,
      ruleset,
    });

    const battle = createChampionsModBattle(p1.sets, p2.sets, {
      doubles: true,
      seed: rng.showdownSeed(),
    });
    const adm = canRunInEngine(battle);
    if (!adm.supported) continue;

    const ctx = compileContextFromBattle(battle);
    const initialState = stateFromBattle(ctx, battle);
    if (initialState.phase.kind !== 'turn') continue;

    return {
      split: options.split,
      seed: options.seed,
      splitSeed,
      p1,
      p2,
      battle,
      ctx,
      initialState,
    };
  }

  throw new Error(`Failed to generate engine-supported matchup for split=${options.split}, seed=${options.seed}`);
}

// ============================================================================
// Fast Mixed-Policy Mid-Game State Sampler
// ============================================================================

function countAlive(state: DynamicState, sideIdx: 0 | 1): number {
  let n = 0;
  const mons = state.sides[sideIdx].pokemon;
  for (let i = 0; i < mons.length; i++) {
    if (!mons[i].fainted && mons[i].hp > 0) n++;
  }
  return n;
}

function scoreSlotActionForRollout(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  act: SlotAction
): number {
  if (act.kind === 'pass') return 0;

  const oppSideIdx: 0 | 1 = sideIdx === 0 ? 1 : 0;
  const mySide = state.sides[sideIdx];
  const oppSide = state.sides[oppSideIdx];

  if (act.kind === 'switch') {
    const curIdx = mySide.active[act.slot];
    const inIdx = act.benchIndex;
    const inPoke = mySide.pokemon[inIdx];
    const inSp = ctx.sides[sideIdx].team[inIdx];
    const inHpFrac = inPoke.hp / Math.max(1, inSp.maxhp);
    let score = (inHpFrac - 0.5) * 18;
    if (curIdx >= 0) {
      const curPoke = mySide.pokemon[curIdx];
      const curSp = ctx.sides[sideIdx].team[curIdx];
      const curHpFrac = curPoke.hp / Math.max(1, curSp.maxhp);
      if (curHpFrac < 0.3) score += 14;
      if (curPoke.boosts[0] <= -2 || curPoke.boosts[2] <= -2) score += 16;
    }
    return score;
  }

  const pokeIdx = mySide.active[act.slot];
  if (pokeIdx < 0) return -100;
  const poke = mySide.pokemon[pokeIdx];
  const sp = ctx.sides[sideIdx].team[pokeIdx];
  if (act.moveIndex < 0) return -50;
  const move = activeMoves(sp, poke)[act.moveIndex];
  if (!move) return -100;

  const megaBonus = act.mega ? 14 : 0;

  // Never target own ally with damaging attack (except Pollen Puff heal)
  if (
    act.targetSide === sideIdx &&
    act.targetSlot !== act.slot &&
    move.category !== 'Status' &&
    move.specialKind !== 'pollen-puff'
  ) {
    return -500;
  }

  if (move.specialKind === 'fake-out') {
    return (poke.activeTurns === 0 ? 78 : -250) + megaBonus;
  }
  if (
    move.specialKind === 'protect' ||
    move.specialKind === 'spiky-shield' ||
    move.specialKind === 'kings-shield' ||
    move.specialKind === 'baneful-bunker' ||
    move.specialKind === 'wide-guard' ||
    move.specialKind === 'quick-guard' ||
    move.specialKind === 'endure'
  ) {
    if (poke.protectStreak >= 2) return -160;
    const hpFrac = poke.hp / Math.max(1, sp.maxhp);
    const base = poke.protectStreak === 0 ? (hpFrac < 0.45 ? 48 : 22) : -40;
    return base + megaBonus;
  }
  if (move.specialKind === 'tailwind') {
    return (mySide.tailwindTurns === 0 ? 72 : -180) + megaBonus;
  }
  if (move.specialKind === 'trick-room') {
    return (state.field.trickRoomTurns === 0 ? 75 : -150) + megaBonus;
  }
  if (move.specialKind === 'redirect') {
    return 46 + megaBonus;
  }
  if (move.specialKind === 'helping-hand') {
    return 30 + megaBonus;
  }
  if (
    move.specialKind === 'reflect' ||
    move.specialKind === 'light-screen' ||
    move.specialKind === 'aurora-veil'
  ) {
    return 52 + megaBonus;
  }

  if (move.category === 'Status') {
    if (move.statusInflict) {
      const ts = act.targetSlot ?? 0;
      const oIdx = oppSide.active[ts];
      if (oIdx >= 0 && oppSide.pokemon[oIdx].status !== '') return -80;
      return 42 + megaBonus;
    }
    if (move.selfBoosts) return 44 + megaBonus;
    return 24 + megaBonus;
  }

  // Damaging move estimate
  const useMega = !!act.mega && !!sp.megaForme;
  const stats = useMega ? sp.megaForme!.stats : activeStats(sp, poke);
  const myTypes = useMega ? sp.megaForme!.types : activeTypes(sp, poke);
  const off = move.category === 'Physical' ? stats.atk : stats.spa;
  const stab = myTypes.includes(move.type) ? 1.5 : 1.0;
  const acc = move.accuracy === true ? 1 : move.accuracy / 100;
  const bp = Math.max(20, move.basePower || 65);

  let bestThreat = 0;
  const evalTarget = (tSide: 0 | 1, tSlot: number) => {
    const fIdx = state.sides[tSide].active[tSlot];
    if (fIdx < 0) return 0;
    const fp = state.sides[tSide].pokemon[fIdx];
    if (fp.fainted || fp.hp <= 0) return 0;
    const fSp = ctx.sides[tSide].team[fIdx];
    const fStats = activeStats(fSp, fp);
    const fTypes = activeTypes(fSp, fp);
    const def = Math.max(1, move.category === 'Physical' ? fStats.def : fStats.spd);
    const effInfo = typeEffectiveness(ctx, move.type, fTypes, false, move.specialKind);
    const eff = effInfo.immune ? 0 : Math.pow(2, effInfo.mod);
    return (bp * stab * eff * off * acc) / (def * 3.2);
  };

  if (move.target === 'allAdjacentFoes' || move.target === 'allAdjacent') {
    bestThreat = (evalTarget(oppSideIdx, 0) + evalTarget(oppSideIdx, 1)) * 0.75;
    if (move.target === 'allAdjacent') {
      const allySlot = act.slot === 0 ? 1 : 0;
      const aIdx = mySide.active[allySlot];
      if (aIdx >= 0 && !mySide.pokemon[aIdx].fainted) {
        const aSp = ctx.sides[sideIdx].team[aIdx];
        const aP = mySide.pokemon[aIdx];
        if (move.type !== 'Ground' || isGrounded(aSp, aP, state)) {
          bestThreat -= evalTarget(sideIdx, allySlot) * 0.6;
        }
      }
    }
  } else {
    bestThreat = evalTarget(act.targetSide ?? oppSideIdx, act.targetSlot ?? 0);
  }

  const mySpe = effectiveSpeed(ctx, state, sideIdx, pokeIdx);
  const prioBonus = move.priority > 0 ? 12 : mySpe > 100 ? 4 : 0;
  return Math.min(110, bestThreat) + prioBonus + megaBonus + (move.selfSwitch ? 8 : 0);
}

function chooseRolloutAction(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  legalActions: readonly SideAction[],
  policy: RolloutPolicyKind,
  rng: SeededRng
): SideAction {
  if (legalActions.length <= 1) return legalActions[0];
  if (state.phase.kind === 'switch' || policy === 'random') {
    return rng.pick(legalActions);
  }
  if (policy === 'mixed-explore' && rng.chance(0.3)) {
    return rng.pick(legalActions);
  }

  const slotScoreCache = new Map<string, number>();
  const keyOf = (a: SlotAction) =>
    a.kind === 'move'
      ? `m:${a.slot}:${a.moveIndex}:${a.targetSide ?? -1}:${a.targetSlot ?? -1}:${a.mega ? 1 : 0}`
      : a.kind === 'switch'
        ? `s:${a.slot}:${a.benchIndex}`
        : `p:${a.slot}`;

  const getSlotScore = (a: SlotAction): number => {
    const k = keyOf(a);
    let s = slotScoreCache.get(k);
    if (s === undefined) {
      s = scoreSlotActionForRollout(ctx, state, sideIdx, a);
      slotScoreCache.set(k, s);
    }
    return s;
  };

  const scores = new Float64Array(legalActions.length);
  let maxScore = -Infinity;
  for (let i = 0; i < legalActions.length; i++) {
    const pair = legalActions[i];
    let s = getSlotScore(pair[0]) + (pair[1] ? getSlotScore(pair[1]) : 0);
    if (pair.length === 2) {
      const a0 = pair[0];
      const a1 = pair[1];
      if (
        a0.kind === 'move' &&
        a1.kind === 'move' &&
        a0.moveIndex >= 0 &&
        a1.moveIndex >= 0
      ) {
        const p0Idx = state.sides[sideIdx].active[0];
        const p1Idx = state.sides[sideIdx].active[1];
        if (p0Idx >= 0 && p1Idx >= 0) {
          const m0 = activeMoves(ctx.sides[sideIdx].team[p0Idx], state.sides[sideIdx].pokemon[p0Idx])[a0.moveIndex];
          const m1 = activeMoves(ctx.sides[sideIdx].team[p1Idx], state.sides[sideIdx].pokemon[p1Idx])[a1.moveIndex];
          const isProt = (k?: string) =>
            k === 'protect' || k === 'spiky-shield' || k === 'kings-shield' || k === 'baneful-bunker';
          if (isProt(m0?.specialKind) && isProt(m1?.specialKind)) s -= 25;
        }
      }
    }
    scores[i] = s;
    if (s > maxScore) maxScore = s;
  }

  if (policy === 'heuristic-greedy') {
    const bestIndices: number[] = [];
    for (let i = 0; i < scores.length; i++) {
      if (scores[i] >= maxScore - 2) bestIndices.push(i);
    }
    return legalActions[rng.pick(bestIndices)];
  }

  const temp = policy === 'heuristic-softmax' ? 14 : 24;
  let sumW = 0;
  const weights = new Float64Array(scores.length);
  for (let i = 0; i < scores.length; i++) {
    const w = Math.exp(Math.max(-30, (scores[i] - maxScore) / temp));
    weights[i] = w;
    sumW += w;
  }
  let r = rng.next() * sumW;
  for (let i = 0; i < weights.length; i++) {
    r -= weights[i];
    if (r <= 0) return legalActions[i];
  }
  return legalActions[legalActions.length - 1];
}

function applyMildPerturbation(
  ctx: StaticBattleContext,
  state: DynamicState,
  rng: SeededRng
): void {
  // Mild realistic HP chip on active leads (70%..100% HP) so early turns explore asymmetric thresholds
  for (const s of [0, 1] as const) {
    for (const slot of state.sides[s].active) {
      if (slot < 0) continue;
      const p = state.sides[s].pokemon[slot];
      if (p.fainted) continue;
      if (rng.chance(0.45)) {
        const maxhp = ctx.sides[s].team[slot].maxhp;
        const frac = 0.65 + rng.next() * 0.35;
        p.hp = Math.max(1, Math.min(maxhp, Math.round(maxhp * frac)));
      }
    }
  }
}

export function sampleTrainingStates(options: SampleTrainingStatesOptions): SampleTrainingStatesResult {
  const t0 = performance.now();
  const splitSeed = options.splitSeed ?? DEFAULT_SPLIT_SEED;
  const ruleset = options.ruleset ?? 'regmd';
  const minTurn = Math.max(1, options.minTurn ?? 1);
  const maxTurn = Math.max(minTurn, options.maxTurn ?? 10);
  const perturbations = options.perturbations ?? true;
  const bothSides = options.bothSides ?? true;
  const maxMatchups = options.maxMatchups ?? Math.max(25, options.count * 3);

  const rng = new SeededRng(options.seed);
  const states: SampledTrainingState[] = [];
  const shapeCounts: Record<string, number> = {};
  const turnCounts: Record<number, number> = {};
  const policyCounts: Record<RolloutPolicyKind, number> = {
    'heuristic-greedy': 0,
    'heuristic-softmax': 0,
    'mixed-explore': 0,
    random: 0,
  };

  const policies: readonly {item: RolloutPolicyKind; weight: number}[] = [
    {item: 'heuristic-softmax', weight: 45},
    {item: 'heuristic-greedy', weight: 25},
    {item: 'mixed-explore', weight: 20},
    {item: 'random', weight: 10},
  ];

  let matchupsRun = 0;
  let totalTurnsStepped = 0;
  let forcedSwitchesSkipped = 0;

  while (states.length < options.count && matchupsRun < maxMatchups) {
    const matchupSeed = mixSeed(options.seed, matchupsRun + 1, 0x9e37);
    const matchup = generateSyntheticMatchup({
      split: options.split,
      seed: matchupSeed,
      splitSeed,
      ruleset,
    });
    matchupsRun++;

    const policy0 = rng.pickWeighted(policies);
    const policy1 = rng.pickWeighted(policies);
    let cur = cloneState(matchup.initialState);
    if (perturbations && rng.chance(0.25)) {
      applyMildPerturbation(matchup.ctx, cur, rng);
    }

    let turn = 1;
    let fourVFourFromMatchup = 0;

    while (turn <= maxTurn && cur.phase.kind !== 'ended' && states.length < options.count) {
      // Resolve any pending forced-switch or pivot-switch phases without recording them
      let switchGuard = 0;
      while (cur.phase.kind === 'switch' && switchGuard < 12) {
        const sw0 = legalSideActions(matchup.ctx, cur, 0);
        const sw1 = legalSideActions(matchup.ctx, cur, 1);
        const a0 = sw0.length > 0 ? rng.pick(sw0) : ([{kind: 'pass', slot: 0}, {kind: 'pass', slot: 1}] as SideAction);
        const a1 = sw1.length > 0 ? rng.pick(sw1) : ([{kind: 'pass', slot: 0}, {kind: 'pass', slot: 1}] as SideAction);
        const swRes = stepBattle(matchup.ctx, cur, a0, a1, {
          mode: 'compute',
          hpOutputMode: 'discrete',
          rng: () => rng.next(),
        });
        cur = swRes.outcomes[0].state;
        forcedSwitchesSkipped++;
        switchGuard++;
      }

      if (cur.phase.kind !== 'turn') break;

      const alive0 = countAlive(cur, 0);
      const alive1 = countAlive(cur, 1);
      const shape = `${alive0}v${alive1}`;

      const legal0 = legalSideActions(matchup.ctx, cur, 0);
      const legal1 = legalSideActions(matchup.ctx, cur, 1);

      if (turn >= minTurn) {
        const is4v4 = alive0 === 4 && alive1 === 4;
        // Cap 4v4 samples per matchup so mid-game/endgame shapes (4v3, 3v3, 3v2) are well represented
        const acceptShape = !is4v4 || fourVFourFromMatchup < 2;
        if (acceptShape) {
          const sidesToSample: readonly (0 | 1)[] = bothSides
            ? (rng.chance(0.5) ? [0, 1] : [1, 0])
            : [rng.chance(0.5) ? 0 : 1];

          for (const sIdx of sidesToSample) {
            if (states.length >= options.count) break;
            const lActs = sIdx === 0 ? legal0 : legal1;
            if (lActs.length <= 1) continue;
            const pol = sIdx === 0 ? policy0 : policy1;
            states.push({
              ctx: matchup.ctx,
              state: cloneState(cur),
              sideIdx: sIdx,
              turn,
              alive: [alive0, alive1],
              shape,
              split: options.split,
              matchupSeed,
              archetypes: [matchup.p1.archetype, matchup.p2.archetype],
              policyKind: pol,
              legalActionCount: lActs.length,
            });
            shapeCounts[shape] = (shapeCounts[shape] ?? 0) + 1;
            turnCounts[turn] = (turnCounts[turn] ?? 0) + 1;
            policyCounts[pol]++;
            if (is4v4) fourVFourFromMatchup++;
          }
        }
      }

      if (states.length >= options.count || turn >= maxTurn) break;

      const act0 = chooseRolloutAction(matchup.ctx, cur, 0, legal0, policy0, rng);
      const act1 = chooseRolloutAction(matchup.ctx, cur, 1, legal1, policy1, rng);
      const res = stepBattle(matchup.ctx, cur, act0, act1, {
        mode: 'compute',
        hpOutputMode: 'discrete',
        rng: () => rng.next(),
      });
      cur = res.outcomes[0].state;
      totalTurnsStepped++;
      turn++;
    }
  }

  return {
    states,
    stats: {
      requested: options.count,
      collected: states.length,
      matchupsRun,
      totalTurnsStepped,
      forcedSwitchesSkipped,
      shapeCounts,
      turnCounts,
      policyCounts,
      elapsedMs: performance.now() - t0,
    },
  };
}
