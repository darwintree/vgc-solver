import type {CompiledAbilitySpec} from '../engine/effects/abilities';
import type {CompiledItemSpec, ItemArchetype} from '../engine/effects/items';
import type {RulesetConfig} from '../engine/ruleset';
import type {
  BattlePhase,
  BoostArray,
  BoostStat,
  DynamicState,
  FieldState,
  FutureMoveSlot,
  HpDist,
  MoveCategory,
  MoveSpecialKind,
  MoveTargetType,
  PendingQueuedAction,
  PendingSwitchSlot,
  PokemonState,
  SideAction,
  SideState,
  StaticBattleContext,
  StaticFormeData,
  StaticMoveData,
  StaticPokemonData,
  StaticStats,
  StatusId,
  TerrainId,
  WeatherId,
} from '../engine/types';

export const ABI_MAGIC = Buffer.from('VGCN', 'ascii');
export const ABI_VERSION = 2;
export const PAYLOAD_STATIC_CONTEXT = 1;
export const PAYLOAD_PERSISTENT_STATE = 2;
export const PAYLOAD_SIDE_ACTION = 3;
export const PAYLOAD_SIDE_ACTION_LIST = 4;

const TYPE_NAMES = [
  'Normal', 'Fire', 'Water', 'Electric', 'Grass', 'Ice',
  'Fighting', 'Poison', 'Ground', 'Flying', 'Psychic', 'Bug',
  'Rock', 'Ghost', 'Dragon', 'Dark', 'Steel', 'Fairy',
] as const;
const TYPE_TO_ID = new Map<string, number>(TYPE_NAMES.map((t, i) => [t, i]));
const TYPE_NONE = 18;

const STATUS_IDS: readonly StatusId[] = ['', 'par', 'brn', 'psn', 'tox', 'slp', 'frz'];
const STATUS_TO_ID = new Map<string, number>(STATUS_IDS.map((s, i) => [s, i]));

const WEATHER_IDS: readonly WeatherId[] = ['', 'sun', 'rain', 'sand', 'snow'];
const WEATHER_TO_ID = new Map<string, number>(WEATHER_IDS.map((w, i) => [w, i]));

const TERRAIN_IDS: readonly TerrainId[] = ['', 'electric', 'grassy', 'misty', 'psychic'];
const TERRAIN_TO_ID = new Map<string, number>(TERRAIN_IDS.map((t, i) => [t, i]));

const BOOST_STATS: readonly BoostStat[] = ['atk', 'def', 'spa', 'spd', 'spe', 'acc', 'eva'];
const BOOST_TO_ID = new Map<string, number>(BOOST_STATS.map((b, i) => [b, i]));

const MOVE_CATEGORIES: readonly MoveCategory[] = ['Physical', 'Special', 'Status'];
const MOVE_CATEGORY_TO_ID = new Map<string, number>(MOVE_CATEGORIES.map((c, i) => [c, i]));

const MOVE_TARGETS: readonly MoveTargetType[] = [
  'normal', 'self', 'allAdjacentFoes', 'allAdjacent', 'foeSide', 'allySide',
  'adjacentAlly', 'adjacentAllyOrSelf', 'adjacentFoe', 'randomNormal', 'scripted', 'any',
];
const MOVE_TARGET_TO_ID = new Map<string, number>(MOVE_TARGETS.map((t, i) => [t, i]));

const ITEM_ARCHETYPES: readonly ItemArchetype[] = [
  'none', 'mega-stone', 'type-boost', 'resist-berry', 'status-berry', 'terrain-seed',
  'weather-rock', 'terrain-extender', 'light-clay', 'life-orb', 'focus-sash', 'focus-band',
  'sitrus-berry', 'oran-berry', 'leftovers', 'choice-scarf', 'rocky-helmet', 'air-balloon',
  'scope-lens', 'expert-belt', 'muscle-band', 'wise-glasses', 'wide-lens', 'zoom-lens',
  'white-herb', 'eject-button', 'red-card', 'leppa-berry', 'shell-bell', 'big-root',
  'bright-powder', 'quick-claw', 'kings-rock', 'metronome', 'normal-gem', 'iron-ball',
  'light-ball', 'leek', 'mental-herb', 'shed-shell', 'binding-band', 'safety-goggles',
  'power-herb', 'adrenaline-orb', 'assault-vest', 'choice-band', 'choice-specs',
  'flame-orb', 'mirror-herb', 'toxic-orb', 'weakness-policy',
];
const ITEM_ARCHETYPE_TO_ID = new Map<string, number>(ITEM_ARCHETYPES.map((a, i) => [a, i]));

const MOVE_SPECIAL_KINDS: readonly MoveSpecialKind[] = [
  'standard', 'struggle', 'protect', 'spiky-shield', 'kings-shield', 'baneful-bunker',
  'wide-guard', 'quick-guard', 'endure', 'sucker-punch', 'upper-hand', 'fake-out',
  'knock-off', 'encore', 'taunt', 'substitute', 'throat-chop', 'cures-burn',
  'heal-half', 'roost', 'heal-weather', 'rest', 'facade', 'hex',
  'venoshock', 'acrobatics', 'body-press', 'foul-play', 'psyshock', 'hp-scaled-bp',
  'stored-power', 'brine', 'weather-ball', 'terrain-pulse', 'expanding-force', 'rising-voltage',
  'weight-target', 'weight-ratio', 'gyro-ball', 'electro-ball', 'flail', 'hard-press',
  'last-respects', 'rage-fist', 'payback', 'avalanche', 'assurance', 'lash-out',
  'stomping-tantrum', 'triple-axel', 'fickle-beam', 'grav-apple', 'freeze-dry', 'flying-press',
  'weather-acc-rain', 'weather-acc-snow', 'grassy-glide', 'crash-recoil', 'steel-beam', 'ohko',
  'counter', 'mirror-coat', 'metal-burst', 'half-hp', 'endeavor', 'final-gambit',
  'self-ko', 'screen-break', 'feint', 'clear-smog', 'haze', 'curse',
  'belly-drum', 'clangorous-soul', 'no-retreat', 'burn-up', 'double-shock', 'glaive-rush',
  'syrup-bomb', 'fell-stinger', 'ceaseless-edge', 'stone-axe', 'ice-spinner', 'steel-roller',
  'poltergeist', 'pollen-puff', 'heal-pulse', 'heal-bell', 'strength-sap', 'pain-split',
  'disable', 'torment', 'perish-song', 'destiny-bond', 'court-change', 'corrosive-gas',
  'soak', 'magic-powder', 'trick-or-treat', 'forests-curse', 'topsy-turvy', 'psych-up',
  'power-swap', 'guard-swap', 'speed-swap', 'acupressure', 'spite', 'trap-target',
  'partial-trap', 'focus-energy', 'dragon-cheer', 'charge', 'aqua-ring', 'ingrain',
  'smack-down', 'safeguard', 'gravity', 'fairy-lock', 'magic-room', 'wonder-room',
  'wish', 'future-sight', 'solar-beam', 'meteor-beam', 'electro-shot', 'two-turn-invuln',
  'sky-attack', 'ally-switch', 'after-you', 'quash', 'stealth-rock', 'spikes',
  'toxic-spikes', 'sticky-web', 'hazard-clear-self', 'defog', 'tidy-up', 'reflect',
  'light-screen', 'aurora-veil', 'tailwind', 'trick-room', 'set-weather', 'set-terrain',
  'force-switch', 'parting-shot', 'chilly-reception', 'helping-hand', 'redirect', 'tri-attack',
  'leech-seed', 'yawn', 'snore', 'belch', 'last-resort', 'uproar',
  'flinch-only-turn1', 'raging-bull', 'beak-blast', 'electrify', 'octolock', 'power-shift',
  'stuff-cheeks', 'steal-item', 'trick', 'attract', 'aura-wheel', 'baton-pass',
  'beat-up', 'steal-berry', 'copycat', 'entrainment', 'fling', 'focus-punch',
  'gastro-acid', 'guard-split', 'healing-wish', 'imprison', 'instruct', 'lock-on',
  'magnetic-flux', 'magnet-rise', 'power-split', 'power-trick', 'recycle', 'reflect-type',
  'revival-blessing', 'role-play', 'round', 'shed-tail', 'shell-side-arm', 'simple-beam',
  'skill-swap', 'sleep-talk', 'spit-up', 'stockpile', 'swallow', 'teatime',
  'transform', 'worry-seed', 'crush-grip', 'conversion', 'conversion2', 'doodle',
  'order-up',
];
const MOVE_SPECIAL_KIND_TO_ID = new Map<string, number>(MOVE_SPECIAL_KINDS.map((k, i) => [k, i]));

/** Exact bit order matching `ability_flag::*` in `native/vgc-core/src/context.rs`. */
const ABILITY_FLAG_KEYS: readonly (keyof CompiledAbilitySpec)[] = [
  // Word 0 (0..63)
  'grassPelt', 'cloudNine', 'liquidVoice', 'immuneHealQuarter', 'drySkin', 'flashFire',
  'soundproof', 'bulletproof', 'goodAsGold', 'hugePower', 'toughClaws', 'technician',
  'sheerForce', 'sharpness', 'strongJaw', 'ironFist', 'megaLauncher', 'reckless',
  'adaptability', 'tintedLens', 'sniper', 'sandForce', 'guts', 'marvelScale',
  'hustle', 'waterBubble', 'punkRock', 'megaSol', 'analytic', 'fairyAura',
  'steelySpirit', 'stakeout', 'supremeOverlord', 'plusMinus', 'merciless', 'parentalBond',
  'multiscale', 'teraShell', 'auraGuard', 'filter', 'thickFat', 'furCoat',
  'fluffy', 'iceScales', 'heatproof', 'purifyingSalt', 'battleArmor', 'shieldDust',
  'overcoat', 'magicGuard', 'unaware', 'friendGuard', 'telepathy', 'damp',
  'intimidate', 'curiousMedicine', 'hospitality', 'screenCleaner', 'supersweetSyrup', 'regenerator',
  'naturalCure', 'moxie', 'eelevate', 'disguise',
  // Word 1 (64..127)
  'sturdy', 'stamina', 'roughSkin', 'aftermath', 'innardsOut', 'effectSpore',
  'gooey', 'poisonTouch', 'stench', 'spicyspray', 'angerPoint', 'electromorphosis',
  'rattled', 'thermalExchange', 'sandSpit', 'seedSower', 'toxicDebris', 'defiant',
  'competitive', 'guardDog', 'mirrorArmor', 'opportunist', 'synchronize', 'steadfast',
  'clearBody', 'hyperCutter', 'bigPecks', 'innerFocus', 'oblivious', 'ownTempo',
  'aromaVeil', 'flowerVeil', 'sweetVeil', 'leafGuard', 'corrosion', 'earlyBird',
  'contrary', 'prankster', 'galeWings', 'moldBreaker', 'protectBypassContact', 'infiltrator',
  'compoundEyes', 'noGuard', 'sereneGrace', 'skillLink', 'superLuck', 'speedBoost',
  'protean', 'rockHead', 'unburden', 'weakArmor', 'justified', 'berserk',
  'scrappy', 'priorityBlock', 'magicBounce', 'pressure', 'healer', 'hydration',
  'shedSkin', 'harvest', 'rainDish', 'iceBody',
  // Word 2 (128..179)
  'solarPower', 'poisonHeal', 'quickFeet', 'lightMetal', 'heavyMetal', 'longReach',
  'stickyHold', 'suctionCups', 'klutz', 'unnerve', 'cheekPouch', 'ripen',
  'gluttony', 'liquidOoze', 'shadowTag', 'stalwart', 'stall', 'quickDraw',
  'tangledFeet', 'rivalry', 'cursedBody', 'cuteCharm', 'moody', 'cudChew',
  'emergencyExit', 'mimicry', 'battleBond', 'mummy', 'wanderingSpirit', 'trace',
  'receiver', 'magician', 'pickpocket', 'symbiosis', 'illusion', 'zeroToHero',
  'iceFace', 'shieldsDown', 'stanceChange', 'forecast', 'hungerSwitch', 'gulpMissile',
  'imposter', 'toxicBoost', 'waterCompaction', 'download', 'slowStart', 'colorChange',
  'costar', 'commander', 'curesBurnOnStart', 'noOpInBattle',
];

const HP_THRESHOLD_TO_ID: Record<string, number> = {
  'none': 0,
  'pinch-third': 1,
  'half-maxhp': 2,
  'half-maxhp-pivot': 3,
  'below-maxhp': 4,
  'unsafe-self': 5,
};

const HP_MONOTONE_TO_ID: Record<string, number> = {
  'safe': 0,
  'unsafe-self': 1,
  'unsafe-target': 2,
  'unsafe-both': 3,
};

const INVULN_IDS = ['', 'fly', 'dig', 'dive', 'shadow'] as const;
const INVULN_TO_ID = new Map<string, number>(INVULN_IDS.map((v, i) => [v, i]));

const FNV_OFFSET_BASIS = 0xcbf29ce484222325n;
const FNV_PRIME = 0x100000001b3n;
const U64_MASK = 0xffffffffffffffffn;

/** Deterministic 64-bit FNV-1a hash for string IDs (empty string -> 0n). */
export function hashId(id: string): bigint {
  if (!id) return 0n;
  let h = FNV_OFFSET_BASIS;
  for (let i = 0; i < id.length; i++) {
    h ^= BigInt(id.charCodeAt(i) & 0xff);
    h = (h * FNV_PRIME) & U64_MASK;
  }
  return h === 0n ? 1n : h;
}

const ctxStringReverseMap = new WeakMap<StaticBattleContext, Map<bigint, string>>();

function getStringMap(ctx: StaticBattleContext): Map<bigint, string> {
  let map = ctxStringReverseMap.get(ctx);
  if (!map) {
    map = new Map<bigint, string>();
    const reg = (s: string) => {
      if (s) map!.set(hashId(s), s);
    };
    reg(ctx.struggleMove.id);
    for (const side of ctx.sides) {
      for (const sp of side.team) {
        reg(sp.speciesId);
        reg(sp.abilityId);
        reg(sp.itemId);
        if (sp.megaForme) {
          reg(sp.megaForme.speciesId);
          reg(sp.megaForme.abilityId);
        }
        for (const [k, af] of Object.entries(sp.altFormes)) {
          reg(k);
          reg(af.speciesId);
          reg(af.abilityId);
        }
        for (const mv of sp.moves) reg(mv.id);
      }
    }
    for (const k of ctx.itemSpecCache.keys()) reg(k);
    ctxStringReverseMap.set(ctx, map);
  }
  return map;
}

function registerHash(map: Map<bigint, string>, s: string): bigint {
  if (!s) return 0n;
  const h = hashId(s);
  map.set(h, s);
  return h;
}

function sortedAltFormeKeys(sp: StaticPokemonData): string[] {
  return Object.keys(sp.altFormes).sort();
}

function encodeTypeId(t: string | undefined): number {
  if (!t) return TYPE_NONE;
  return TYPE_TO_ID.get(t) ?? TYPE_NONE;
}

function decodeTypeId(id: number): string | null {
  if (id < 0 || id >= TYPE_NAMES.length) return null;
  return TYPE_NAMES[id];
}

export class BinWriter {
  private buf: Buffer;
  private pos = 0;

  constructor(initialCap = 2048) {
    this.buf = Buffer.allocUnsafe(initialCap);
  }

  private ensure(n: number): void {
    if (this.pos + n <= this.buf.length) return;
    let next = this.buf.length * 2;
    while (next < this.pos + n) next *= 2;
    const grown = Buffer.allocUnsafe(next);
    this.buf.copy(grown, 0, 0, this.pos);
    this.buf = grown;
  }

  writeU8(v: number): void {
    this.ensure(1);
    this.buf[this.pos++] = v & 0xff;
  }

  writeI8(v: number): void {
    this.ensure(1);
    this.buf.writeInt8(v, this.pos);
    this.pos += 1;
  }

  writeBool(v: boolean): void {
    this.writeU8(v ? 1 : 0);
  }

  writeU16(v: number): void {
    this.ensure(2);
    this.buf.writeUInt16LE(v, this.pos);
    this.pos += 2;
  }

  writeI32(v: number): void {
    this.ensure(4);
    this.buf.writeInt32LE(v, this.pos);
    this.pos += 4;
  }

  writeU32(v: number): void {
    this.ensure(4);
    this.buf.writeUInt32LE(v >>> 0, this.pos);
    this.pos += 4;
  }

  writeU64(v: bigint): void {
    this.ensure(8);
    this.buf.writeBigUInt64LE(v & U64_MASK, this.pos);
    this.pos += 8;
  }

  writeF32(v: number): void {
    this.ensure(4);
    this.buf.writeFloatLE(v, this.pos);
    this.pos += 4;
  }

  writeF64(v: number): void {
    this.ensure(8);
    this.buf.writeDoubleLE(v, this.pos);
    this.pos += 8;
  }

  writeHeader(payloadKind: number): void {
    this.ensure(8);
    ABI_MAGIC.copy(this.buf, this.pos);
    this.pos += 4;
    this.writeU16(ABI_VERSION);
    this.writeU8(payloadKind);
    this.writeU8(0);
  }

  finish(): Buffer {
    return this.buf.subarray(0, this.pos);
  }
}

export class BinReader {
  private readonly view: DataView;
  private readonly bytes: Uint8Array;
  private pos = 0;

  constructor(buf: Uint8Array) {
    this.bytes = buf;
    this.view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  }

  remaining(): number {
    return this.bytes.byteLength - this.pos;
  }

  private check(n: number): void {
    if (this.pos + n > this.bytes.byteLength) {
      throw new Error(`Unexpected EOF reading ${n} bytes (${this.remaining()} remaining)`);
    }
  }

  readU8(): number {
    this.check(1);
    return this.bytes[this.pos++];
  }

  readI8(): number {
    this.check(1);
    const v = this.view.getInt8(this.pos);
    this.pos += 1;
    return v;
  }

  readBool(): boolean {
    const v = this.readU8();
    if (v !== 0 && v !== 1) throw new Error(`Invalid bool byte: ${v}`);
    return v === 1;
  }

  readU16(): number {
    this.check(2);
    const v = this.view.getUint16(this.pos, true);
    this.pos += 2;
    return v;
  }

  readI32(): number {
    this.check(4);
    const v = this.view.getInt32(this.pos, true);
    this.pos += 4;
    return v;
  }

  readU32(): number {
    this.check(4);
    const v = this.view.getUint32(this.pos, true);
    this.pos += 4;
    return v;
  }

  readU64(): bigint {
    this.check(8);
    const v = this.view.getBigUint64(this.pos, true);
    this.pos += 8;
    return v;
  }

  readF64(): number {
    this.check(8);
    const v = this.view.getFloat64(this.pos, true);
    this.pos += 8;
    return v;
  }

  readBytes(n: number): Buffer {
    this.check(n);
    const out = Buffer.from(this.bytes.subarray(this.pos, this.pos + n));
    this.pos += n;
    return out;
  }

  readHeader(expectedKind: number): {abiVersion: number; payloadKind: number} {
    this.check(8);
    for (let i = 0; i < 4; i++) {
      if (this.bytes[this.pos + i] !== ABI_MAGIC[i]) {
        throw new Error('Invalid ABI magic (expected VGCN)');
      }
    }
    this.pos += 4;
    const abiVersion = this.readU16();
    if (abiVersion !== ABI_VERSION) {
      throw new Error(`Unsupported ABI version ${abiVersion} (expected ${ABI_VERSION})`);
    }
    const payloadKind = this.readU8();
    if (payloadKind !== expectedKind) {
      throw new Error(`Wrong payload kind ${payloadKind} (expected ${expectedKind})`);
    }
    this.readU8(); // reserved
    return {abiVersion, payloadKind};
  }
}

function writeStats(w: BinWriter, s: StaticStats): void {
  w.writeU16(s.atk);
  w.writeU16(s.def);
  w.writeU16(s.spa);
  w.writeU16(s.spd);
  w.writeU16(s.spe);
}

function writeRuleset(w: BinWriter, rs: RulesetConfig): void {
  w.writeU8(rs.id === 'champions' ? 0 : 1);
  w.writeF64(rs.paralysisChance);
  const sdCount = Math.min(4, rs.sleepDurationWeights.length);
  w.writeU8(sdCount);
  for (let i = 0; i < sdCount; i++) {
    w.writeU8(rs.sleepDurationWeights[i].turns);
    w.writeF64(rs.sleepDurationWeights[i].prob);
  }
  w.writeF64(rs.freezeThawChance);
  w.writeU8(rs.freezeMaxTurns);
  w.writeBool(rs.trickRoomNegatesSpeed);
  w.writeBool(rs.megaEvolutionEnabled);
  w.writeF64(rs.protectBypassMultiplier);
  w.writeF64(rs.healerChance);
  w.writeBool(rs.flashFirePersistsOnAbilityChange);
  w.writeBool(rs.stalwartBypassesSub);
  w.writeF64(rs.toxicBoostMultiplier);
  w.writeBool(rs.lastResortDisablesInSelection);
  w.writeBool(rs.commanderRedirectsAttacks);
}

function writeAbilitySpec(w: BinWriter, ab: CompiledAbilitySpec): void {
  w.writeU64(hashId(ab.id));
  w.writeBool(ab.supported);
  w.writeU64(BigInt(ab.featureBits >>> 0));

  let optFlags = 0;
  if (ab.optTraits.mutatesAbilities) optFlags |= 1 << 0;
  if (ab.optTraits.mutatesBerry) optFlags |= 1 << 1;
  if (ab.optTraits.canHealSelf) optFlags |= 1 << 2;
  if (ab.optTraits.canHealFoe) optFlags |= 1 << 3;
  if (ab.optTraits.readsGlobalBoosts) optFlags |= 1 << 4;
  if (ab.optTraits.damagesAttackerOnHit) optFlags |= 1 << 5;
  w.writeU8(optFlags);
  w.writeU8(HP_THRESHOLD_TO_ID[ab.optTraits.hpThreshold] ?? 0);

  w.writeU8(WEATHER_TO_ID.get(ab.setsWeather ?? '') ?? 0);
  w.writeU8(TERRAIN_TO_ID.get(ab.setsTerrain ?? '') ?? 0);
  w.writeU8(WEATHER_TO_ID.get(ab.speedDoubleWeather ?? '') ?? 0);
  w.writeU8(TERRAIN_TO_ID.get(ab.speedDoubleTerrain ?? '') ?? 0);
  w.writeU8(WEATHER_TO_ID.get(ab.evasionWeather ?? '') ?? 0);
  w.writeU8(encodeTypeId(ab.pinchType));
  w.writeU8(encodeTypeId(ab.offenseTypeBoost?.type));
  w.writeF32(ab.offenseTypeBoost?.mult ?? 0);
  w.writeU16(ab.offenseTypeBoost?.den ?? 0);
  w.writeU8(encodeTypeId(ab.ateType));
  w.writeU8(encodeTypeId(ab.immuneType));
  w.writeU8(ab.immuneBoostStat ? (BOOST_TO_ID.get(ab.immuneBoostStat) ?? 255) : 255);
  w.writeI8(ab.immuneBoostStages ?? 0);
  w.writeU8(ab.embodyAspectStat ? (BOOST_TO_ID.get(ab.embodyAspectStat) ?? 255) : 255);
  w.writeU8(STATUS_TO_ID.get(ab.contactStatus?.status ?? '') ?? 0);
  w.writeU8(ab.contactStatus?.chance ?? 0);
  const stImm = ab.statusImmune === 'all' ? 255 : (STATUS_TO_ID.get(ab.statusImmune ?? '') ?? 0);
  w.writeU8(stImm);

  const words = [0n, 0n, 0n];
  for (let bit = 0; bit < ABILITY_FLAG_KEYS.length; bit++) {
    if (ab[ABILITY_FLAG_KEYS[bit]]) {
      const word = bit >> 6;
      const offset = BigInt(bit & 63);
      words[word] |= 1n << offset;
    }
  }
  w.writeU64(words[0]);
  w.writeU64(words[1]);
  w.writeU64(words[2]);
}

function writeItemSpec(w: BinWriter, it: CompiledItemSpec): void {
  w.writeU64(hashId(it.id));
  w.writeU8(ITEM_ARCHETYPE_TO_ID.get(it.archetype) ?? 0);
  w.writeBool(it.supported);
  w.writeBool(it.removable);
  w.writeU64(BigInt(it.featureBits >>> 0));

  let optFlags = 0;
  if (it.optTraits.hpThresholdBerry) optFlags |= 1 << 0;
  if (it.optTraits.breaksFoeHpMonotonicity) optFlags |= 1 << 1;
  if (it.optTraits.canHealWithoutBerry) optFlags |= 1 << 2;
  if (it.optTraits.readsGlobalBoosts) optFlags |= 1 << 3;
  if (it.optTraits.damagesAttackerOnHit) optFlags |= 1 << 4;
  if (it.optTraits.selfRecoilOnAttack) optFlags |= 1 << 5;
  w.writeU8(optFlags);

  w.writeU8(encodeTypeId(it.affectedType));
  let curesStatus = 0;
  if (it.curesStatus === 'any') curesStatus = 7;
  else if (it.curesStatus === 'confusion') curesStatus = 8;
  else if (it.curesStatus) curesStatus = STATUS_TO_ID.get(it.curesStatus) ?? 0;
  w.writeU8(curesStatus);
  w.writeU8(TERRAIN_TO_ID.get(it.seedTerrain ?? '') ?? 0);
  w.writeU8(it.seedStat === 'def' ? 1 : it.seedStat === 'spd' ? 2 : 0);
  w.writeU8(WEATHER_TO_ID.get(it.extendedWeather ?? '') ?? 0);
  w.writeBool(!!it.isBerry);
  w.writeU8(it.flingPower ?? 0);
  w.writeU8(STATUS_TO_ID.get(it.flingStatus ?? '') ?? 0);
  w.writeU8(it.flingVolatile === 'flinch' ? 1 : 0);
}

function writeBoostPartial(w: BinWriter, b: Partial<Record<BoostStat, number>> | null | undefined): void {
  if (!b) {
    w.writeBool(false);
    return;
  }
  w.writeBool(true);
  for (const k of BOOST_STATS) {
    w.writeI8(b[k] ?? 0);
  }
}

function writeMoveSpec(w: BinWriter, m: StaticMoveData): void {
  w.writeU64(hashId(m.id));
  w.writeU8(encodeTypeId(m.type));
  w.writeU8(MOVE_CATEGORY_TO_ID.get(m.category) ?? 0);
  w.writeU16(m.basePower);
  w.writeU8(m.accuracy === true ? 0 : m.accuracy);
  w.writeI8(m.priority);
  w.writeU8(m.pp);
  w.writeU8(m.maxpp);
  w.writeU8(m.critRatio);
  w.writeU8(MOVE_TARGET_TO_ID.get(m.target) ?? 0);

  let flags = 0;
  if (m.contact) flags |= 1 << 0;
  if (m.protectable) flags |= 1 << 1;
  if (m.sound) flags |= 1 << 2;
  if (m.slicing) flags |= 1 << 3;
  if (m.bite) flags |= 1 << 4;
  if (m.punch) flags |= 1 << 5;
  if (m.pulse) flags |= 1 << 6;
  if (m.bullet) flags |= 1 << 7;
  if (m.powder) flags |= 1 << 8;
  if (m.reflectable) flags |= 1 << 9;
  if (m.bypassSub) flags |= 1 << 10;
  if (m.failEncore) flags |= 1 << 11;
  if (m.failCopycat) flags |= 1 << 12;
  if (m.noSleepTalk) flags |= 1 << 13;
  if (m.failInstruct) flags |= 1 << 14;
  if (m.selfSwitch) flags |= 1 << 15;
  if (m.forceSwitch) flags |= 1 << 16;
  if (m.recharge) flags |= 1 << 17;
  if (m.curesBurn) flags |= 1 << 18;
  if (m.knockOff) flags |= 1 << 19;
  if (m.suckerPunch) flags |= 1 << 20;
  if (m.protect) flags |= 1 << 21;
  if (m.encore) flags |= 1 << 22;
  if (m.stealthRock) flags |= 1 << 23;
  if (m.selfLockedMove) flags |= 1 << 24;
  w.writeU32(flags);

  w.writeU8(m.volatileStatus === 'confusion' ? 1 : m.volatileStatus === 'flinch' ? 2 : 0);
  if (m.fixedDamage === 'level') {
    w.writeU8(1);
    w.writeU16(0);
  } else if (typeof m.fixedDamage === 'number') {
    w.writeU8(2);
    w.writeU16(m.fixedDamage);
  } else {
    w.writeU8(0);
    w.writeU16(0);
  }
  if (Array.isArray(m.multihit)) {
    w.writeU8(m.multihit[0]);
    w.writeU8(m.multihit[1]);
  } else if (typeof m.multihit === 'number') {
    w.writeU8(m.multihit);
    w.writeU8(m.multihit);
  } else {
    w.writeU8(0);
    w.writeU8(0);
  }

  writeBoostPartial(w, m.selfBoosts);
  writeBoostPartial(w, m.targetBoosts);
  w.writeU8(STATUS_TO_ID.get(m.statusInflict ?? '') ?? 0);

  w.writeU8(m.secondaries.length);
  for (const sec of m.secondaries) {
    w.writeU8(sec.chance);
    w.writeU8(STATUS_TO_ID.get(sec.status ?? '') ?? 0);
    w.writeU8(sec.volatileStatus === 'flinch' ? 1 : sec.volatileStatus === 'confusion' ? 2 : 0);
    writeBoostPartial(w, sec.boosts);
    writeBoostPartial(w, sec.selfBoosts);
  }

  w.writeU8(m.recoil ? m.recoil[0] : 0);
  w.writeU8(m.recoil ? m.recoil[1] : 0);
  w.writeU8(m.drain ? m.drain[0] : 0);
  w.writeU8(m.drain ? m.drain[1] : 0);
  w.writeU8(WEATHER_TO_ID.get(m.setsWeather ?? '') ?? 0);
  w.writeU8(TERRAIN_TO_ID.get(m.setsTerrain ?? '') ?? 0);
  const skId = MOVE_SPECIAL_KIND_TO_ID.get(m.specialKind);
  if (skId === undefined) {
    throw new Error(`Unknown MoveSpecialKind: ${m.specialKind}`);
  }
  w.writeU16(skId);
  w.writeU8(HP_MONOTONE_TO_ID[m.optTraits.hpMonotone] ?? 0);

  let optFlags = 0;
  if (m.optTraits.hasDrain) optFlags |= 1 << 0;
  if (m.optTraits.canHealSelf) optFlags |= 1 << 1;
  if (m.optTraits.canHealFoe) optFlags |= 1 << 2;
  if (m.optTraits.canMutateBerry) optFlags |= 1 << 3;
  if (m.optTraits.readsGlobalBoosts) optFlags |= 1 << 4;
  if (m.optTraits.dynamicMoveType) optFlags |= 1 << 5;
  if (m.optTraits.canBeSpecial) optFlags |= 1 << 6;
  w.writeU8(optFlags);
}

function writeForme(w: BinWriter, f: StaticFormeData): void {
  w.writeU64(hashId(f.speciesId));
  w.writeU8(encodeTypeId(f.types[0]));
  w.writeU8(encodeTypeId(f.types[1]));
  w.writeU16(Math.max(1, Math.round(f.weightkg * 10)));
  writeStats(w, f.stats);
  writeAbilitySpec(w, f.abilitySpec);
}

function writeStaticPokemon(w: BinWriter, sp: StaticPokemonData): void {
  w.writeU64(hashId(sp.speciesId));
  w.writeU8(sp.level);
  w.writeU8(sp.gender === 'M' ? 1 : sp.gender === 'F' ? 2 : 0);
  w.writeU16(sp.baseAtk);
  w.writeU8(encodeTypeId(sp.baseTypes[0]));
  w.writeU8(encodeTypeId(sp.baseTypes[1]));
  w.writeU16(Math.max(1, Math.round(sp.weightkg * 10)));
  w.writeU16(sp.maxhp);
  writeStats(w, sp.stats);
  writeAbilitySpec(w, sp.abilitySpec);
  writeItemSpec(w, sp.itemSpec);
  w.writeBool(sp.itemRemovable);
  w.writeBool(!!sp.megaForme);
  if (sp.megaForme) writeForme(w, sp.megaForme);
  const altKeys = sortedAltFormeKeys(sp);
  w.writeU8(altKeys.length);
  for (const k of altKeys) writeForme(w, sp.altFormes[k]);
  w.writeU8(sp.moves.length);
  for (const mv of sp.moves) writeMoveSpec(w, mv);
}

/** Encode a `StaticBattleContext` into the versioned `VGCN` binary ABI format. */
export function encodeStaticContext(ctx: StaticBattleContext): Buffer {
  getStringMap(ctx);
  const w = new BinWriter(4096);
  w.writeHeader(PAYLOAD_STATIC_CONTEXT);
  writeRuleset(w, ctx.ruleset);
  w.writeU8(ctx.gameType === 'doubles' ? 1 : 0);
  w.writeU8(ctx.activeCount);
  w.writeBool(ctx.truncBits);
  w.writeU64(BigInt(ctx.featureMask >>> 0));
  w.writeBool(ctx.trackSpaBoost[0]);
  w.writeBool(ctx.trackSpaBoost[1]);
  w.writeBool(ctx.trackSpdBoost[0]);
  w.writeBool(ctx.trackSpdBoost[1]);

  for (let a = 0; a < 18; a++) {
    const row = ctx.typeChart.get(TYPE_NAMES[a]);
    for (let d = 0; d < 18; d++) {
      w.writeI8(row?.get(TYPE_NAMES[d]) ?? 0);
    }
  }

  for (let s = 0; s < 2; s++) {
    const team = ctx.sides[s].team;
    w.writeU8(team.length);
    for (const sp of team) {
      writeStaticPokemon(w, sp);
    }
  }

  writeMoveSpec(w, ctx.struggleMove);
  return w.finish();
}

export interface DecodedContextHeader {
  abiVersion: number;
  rulesetId: 'champions' | 'gen9';
  gameType: 'singles' | 'doubles';
  activeCount: 1 | 2;
  truncBits: boolean;
  featureMask: number;
  trackSpaBoost: [boolean, boolean];
  trackSpdBoost: [boolean, boolean];
}

/** Decode the header & top-level metadata from an encoded `StaticContext` buffer. */
export function decodeStaticContextHeader(buf: Uint8Array): DecodedContextHeader {
  const r = new BinReader(buf);
  const {abiVersion} = r.readHeader(PAYLOAD_STATIC_CONTEXT);
  const rulesetId = r.readU8() === 0 ? 'champions' : 'gen9';
  r.readF64(); // paralysisChance
  const sdCount = r.readU8();
  for (let i = 0; i < sdCount; i++) {
    r.readU8();
    r.readF64();
  }
  r.readF64(); // freezeThawChance
  r.readU8(); // freezeMaxTurns
  r.readBool(); // trickRoomNegatesSpeed
  r.readBool(); // megaEvolutionEnabled
  r.readF64(); // protectBypassMultiplier
  r.readF64(); // healerChance
  r.readBool(); // flashFirePersistsOnAbilityChange
  r.readBool(); // stalwartBypassesSub
  r.readF64(); // toxicBoostMultiplier
  r.readBool(); // lastResortDisablesInSelection
  r.readBool(); // commanderRedirectsAttacks

  const gameType = r.readU8() === 1 ? 'doubles' : 'singles';
  const activeCount = r.readU8() as 1 | 2;
  const truncBits = r.readBool();
  const featureMask = Number(r.readU64() & 0xffffffffn);
  const trackSpaBoost: [boolean, boolean] = [r.readBool(), r.readBool()];
  const trackSpdBoost: [boolean, boolean] = [r.readBool(), r.readBool()];
  return {
    abiVersion,
    rulesetId,
    gameType,
    activeCount,
    truncBits,
    featureMask,
    trackSpaBoost,
    trackSpdBoost,
  };
}

/** Encode cross-turn persistent fields of `DynamicState` into `VGCN` binary ABI format. */
export function encodePersistentState(ctx: StaticBattleContext, state: DynamicState): Buffer {
  const strMap = getStringMap(ctx);
  const w = new BinWriter(1024);
  w.writeHeader(PAYLOAD_PERSISTENT_STATE);

  const f = state.field;
  w.writeU8(WEATHER_TO_ID.get(f.weather) ?? 0);
  w.writeU8(f.weatherTurns);
  w.writeU8(TERRAIN_TO_ID.get(f.terrain) ?? 0);
  w.writeU8(f.terrainTurns);
  w.writeU8(f.trickRoomTurns);
  w.writeU8(f.gravityTurns);
  w.writeU8(f.magicRoomTurns);
  w.writeU8(f.wonderRoomTurns);
  w.writeU8(f.fairyLockTurns);
  w.writeU64(registerHash(strMap, f.lastMoveId));

  for (let s = 0; s < 2; s++) {
    const side = state.sides[s];
    const staticTeam = ctx.sides[s].team;
    const activeLen = side.active.length;
    w.writeU8(activeLen);
    for (let sl = 0; sl < activeLen; sl++) {
      w.writeI8(side.active[sl]);
    }
    w.writeBool(side.megaUsed);
    w.writeBool(side.stealthRock);
    w.writeU8(side.spikes);
    w.writeU8(side.toxicSpikes);
    w.writeBool(side.stickyWeb);
    w.writeU8(side.tailwindTurns);
    w.writeU8(side.reflectTurns);
    w.writeU8(side.lightScreenTurns);
    w.writeU8(side.auroraVeilTurns);
    w.writeU8(side.safeguardTurns);
    for (let sl = 0; sl < activeLen; sl++) {
      w.writeU8(side.wishTurns[sl] ?? 0);
      w.writeU16(side.wishHp[sl] ?? 0);
      w.writeBool(!!side.healingWish[sl]);
      const fm = side.futureMoves[sl];
      if (!fm) {
        w.writeBool(false);
      } else {
        w.writeBool(true);
        w.writeU8(fm.turns);
        w.writeU8(fm.sourceSide);
        w.writeU8(fm.sourceIdx);
        w.writeU64(registerHash(strMap, fm.moveId));
      }
    }

    w.writeU8(side.pokemon.length);
    for (let i = 0; i < side.pokemon.length; i++) {
      const p = side.pokemon[i];
      const sp = staticTeam[i];
      w.writeU16(p.hp);
      if (!p.hpDist || p.hpDist.length === 0) {
        w.writeU16(0);
      } else {
        w.writeU16(p.hpDist.length);
        for (const e of p.hpDist) {
          w.writeU16(e.hp);
          w.writeF64(e.prob);
        }
      }
      w.writeBool(p.fainted);
      w.writeU8(p.pp.length);
      for (const ppVal of p.pp) w.writeU8(ppVal);
      w.writeU8(STATUS_TO_ID.get(p.status) ?? 0);
      w.writeU8(p.statusTurns);
      for (let b = 0; b < 7; b++) w.writeI8(p.boosts[b]);
      w.writeBool(p.itemActive);
      if (p.itemOverride === null) {
        w.writeU8(0);
      } else if (p.itemOverride === '') {
        w.writeU8(1);
      } else {
        w.writeU8(2);
        w.writeU64(registerHash(strMap, p.itemOverride));
      }
      w.writeU64(registerHash(strMap, p.lastItemId));
      w.writeBool(p.ateBerry);
      w.writeU64(registerHash(strMap, p.cudchewBerry));
      w.writeU8(p.cudchewTurns);
      w.writeBool(p.abilityActive);
      w.writeU64(p.abilityOverride !== null ? registerHash(strMap, p.abilityOverride) : 0n);
      w.writeBool(p.gastroAcid);
      w.writeBool(p.abilityUsed);
      w.writeBool(p.megaEvolved);
      const formeIdx = p.formeId && sp ? sortedAltFormeKeys(sp).indexOf(p.formeId) : -1;
      w.writeI8(formeIdx);
      w.writeBool(p.bondTriggered);
      w.writeBool(p.illusionActive);
      w.writeBool(p.disguiseBusted);
      w.writeBool(p.proteanUsed);
      w.writeBool(p.flashFireActive);
      w.writeBool(p.unburdenActive);
      w.writeU16(p.substituteHp);
      if (p.types && p.types.length > 0) {
        w.writeU8(encodeTypeId(p.types[0]));
        w.writeU8(encodeTypeId(p.types[1]));
      } else {
        w.writeU8(TYPE_NONE);
        w.writeU8(TYPE_NONE);
      }
      w.writeU8(p.protectStreak);
      w.writeBool(p.mustRecharge);
      w.writeU8(p.confusionTurns);
      w.writeI8(p.attractSide);
      w.writeI8(p.attractSlot);
      w.writeU8(p.magnetRiseTurns);
      w.writeU8(p.lockOnTurns);
      w.writeI8(p.lockOnSide);
      w.writeI8(p.lockOnSlot);
      w.writeU8(p.stockpileLayers);
      w.writeI8(p.stockpileDef);
      w.writeI8(p.stockpileSpd);
      w.writeBool(p.powerTrick);

      let statMask = 0;
      const so = p.statOverride;
      if (so) {
        if (so.atk !== undefined) statMask |= 1 << 0;
        if (so.def !== undefined) statMask |= 1 << 1;
        if (so.spa !== undefined) statMask |= 1 << 2;
        if (so.spd !== undefined) statMask |= 1 << 3;
        if (so.spe !== undefined) statMask |= 1 << 4;
      }
      w.writeU8(statMask);
      if (so) {
        if (so.atk !== undefined) w.writeU16(so.atk);
        if (so.def !== undefined) w.writeU16(so.def);
        if (so.spa !== undefined) w.writeU16(so.spa);
        if (so.spd !== undefined) w.writeU16(so.spd);
        if (so.spe !== undefined) w.writeU16(so.spe);
      }

      w.writeU8(p.usedMovesMask);
      w.writeBool(p.imprison);
      w.writeI8(p.octolockSide);
      w.writeI8(p.octolockSlot);
      w.writeU8(p.uproarTurns);
      w.writeI8(p.encoreMoveIdx);
      w.writeU8(p.encoreTurns);
      w.writeU8(p.tauntTurns);
      w.writeU8(p.throatChopTurns);
      w.writeI8(p.choiceLockedMoveIdx);
      w.writeI8(p.disabledMoveIdx);
      w.writeU8(p.disabledTurns);
      w.writeBool(p.tormented);
      w.writeI8(p.leechSeedSlot);
      w.writeU8(p.yawnTurns);
      w.writeBool(p.cursed);
      w.writeU8(p.perishTurns);
      w.writeBool(p.trapped);
      w.writeU8(p.partialTrapTurns);
      w.writeBool(p.aquaRing);
      w.writeBool(p.ingrain);
      w.writeBool(p.smackedDown);
      w.writeBool(p.focusEnergy);
      w.writeU8(p.dragonCheer);
      w.writeBool(p.charged);
      w.writeBool(p.glaiveRush);
      w.writeU8(p.syrupBombTurns);
      w.writeBool(p.destinyBond);
      w.writeBool(p.noRetreatUsed);
      w.writeU8(p.timesAttacked);
      w.writeBool(p.lastMoveFailed);
      w.writeI8(p.chargingMoveIdx);
      w.writeI8(p.lockedMoveIdx);
      w.writeU8(p.lockedMoveDuration);
      w.writeU8(p.lockedMoveTrueDuration);
      w.writeU8(INVULN_TO_ID.get(p.invulnerable) ?? 0);
      w.writeI8(p.lastMoveIdx);
      w.writeU64(registerHash(strMap, p.lastMoveId));
      w.writeU8(encodeTypeId(p.lastMoveUsedType));
      w.writeU8(p.slowStartTurns);
      w.writeBool(p.commanding);
      w.writeBool(p.commanded);
      w.writeI8(p.commandedSourceIdx);
      w.writeU8(p.activeTurns);
    }
  }

  if (state.phase.kind === 'turn') {
    w.writeU8(0);
  } else if (state.phase.kind === 'switch') {
    w.writeU8(1);
    w.writeU8(state.phase.pendingSlots.length);
    for (const ps of state.phase.pendingSlots) {
      w.writeU8(ps.side);
      w.writeU8(ps.slot);
      w.writeBool(!!ps.revive);
      w.writeBool(!!ps.batonPass);
      w.writeU16(ps.shedTailHp ?? 0);
    }
    w.writeU8(state.phase.remainingActions.length);
    for (const ra of state.phase.remainingActions) {
      w.writeU8(ra.side);
      w.writeU8(ra.action.slot);
      w.writeI8(ra.action.moveIndex);
      w.writeBool(!!ra.action.mega);
      w.writeI8(ra.action.targetSide ?? -1);
      w.writeI8(ra.action.targetSlot ?? -1);
      w.writeI8(ra.priority);
      w.writeI32(ra.speed);
      w.writeU8(ra.subOrder);
    }
    w.writeBool(state.phase.needsEndOfTurn);
  } else {
    w.writeU8(2);
    w.writeU8(state.phase.winner);
  }

  return w.finish();
}

/** Decode a `VGCN` binary `PersistentState` back into a valid `DynamicState` (with default transient fields). */
export function decodePersistentState(ctx: StaticBattleContext, buf: Uint8Array): DynamicState {
  const strMap = getStringMap(ctx);
  const lookup = (h: bigint): string => (h === 0n ? '' : (strMap.get(h) ?? `h_${h.toString(16)}`));

  const r = new BinReader(buf);
  r.readHeader(PAYLOAD_PERSISTENT_STATE);

  const field: FieldState = {
    weather: WEATHER_IDS[r.readU8()] ?? '',
    weatherTurns: r.readU8(),
    terrain: TERRAIN_IDS[r.readU8()] ?? '',
    terrainTurns: r.readU8(),
    trickRoomTurns: r.readU8(),
    gravityTurns: r.readU8(),
    magicRoomTurns: r.readU8(),
    wonderRoomTurns: r.readU8(),
    fairyLockTurns: r.readU8(),
    lastMoveId: lookup(r.readU64()),
  };

  const sides: SideState[] = [];
  for (let s = 0; s < 2; s++) {
    const staticTeam = ctx.sides[s].team;
    const activeLen = r.readU8();
    const active: number[] = [];
    for (let sl = 0; sl < activeLen; sl++) active.push(r.readI8());

    const megaUsed = r.readBool();
    const stealthRock = r.readBool();
    const spikes = r.readU8();
    const toxicSpikes = r.readU8();
    const stickyWeb = r.readBool();
    const tailwindTurns = r.readU8();
    const reflectTurns = r.readU8();
    const lightScreenTurns = r.readU8();
    const auroraVeilTurns = r.readU8();
    const safeguardTurns = r.readU8();

    const wishTurns: number[] = [];
    const wishHp: number[] = [];
    const healingWish: boolean[] = [];
    const futureMoves: (FutureMoveSlot | null)[] = [];
    for (let sl = 0; sl < activeLen; sl++) {
      wishTurns.push(r.readU8());
      wishHp.push(r.readU16());
      healingWish.push(r.readBool());
      if (r.readBool()) {
        futureMoves.push({
          turns: r.readU8(),
          sourceSide: r.readU8() as 0 | 1,
          sourceIdx: r.readU8(),
          moveId: lookup(r.readU64()),
        });
      } else {
        futureMoves.push(null);
      }
    }

    const teamLen = r.readU8();
    const pokemon: PokemonState[] = [];
    for (let i = 0; i < teamLen; i++) {
      const sp = staticTeam[i];
      const hp = r.readU16();
      const distLen = r.readU16();
      let hpDist: HpDist | null = null;
      if (distLen > 0) {
        hpDist = [];
        for (let k = 0; k < distLen; k++) {
          hpDist.push({hp: r.readU16(), prob: r.readF64()});
        }
      }
      const fainted = r.readBool();
      const ppLen = r.readU8();
      const pp: number[] = [];
      for (let m = 0; m < ppLen; m++) pp.push(r.readU8());
      const status = STATUS_IDS[r.readU8()] ?? '';
      const statusTurns = r.readU8();
      const boosts: BoostArray = [
        r.readI8(), r.readI8(), r.readI8(), r.readI8(), r.readI8(), r.readI8(), r.readI8(),
      ];
      const itemActive = r.readBool();
      const itemOverrideKind = r.readU8();
      let itemOverride: string | null = null;
      if (itemOverrideKind === 1) itemOverride = '';
      else if (itemOverrideKind === 2) itemOverride = lookup(r.readU64());
      const lastItemId = lookup(r.readU64());
      const ateBerry = r.readBool();
      const cudchewBerry = lookup(r.readU64());
      const cudchewTurns = r.readU8();
      const abilityActive = r.readBool();
      const abOvHash = r.readU64();
      const abilityOverride = abOvHash === 0n ? null : lookup(abOvHash);
      const gastroAcid = r.readBool();
      const abilityUsed = r.readBool();
      const megaEvolved = r.readBool();
      const formeIdx = r.readI8();
      const formeId = formeIdx >= 0 && sp ? (sortedAltFormeKeys(sp)[formeIdx] ?? null) : null;
      const bondTriggered = r.readBool();
      const illusionActive = r.readBool();
      const disguiseBusted = r.readBool();
      const proteanUsed = r.readBool();
      const flashFireActive = r.readBool();
      const unburdenActive = r.readBool();
      const substituteHp = r.readU16();
      const t0 = decodeTypeId(r.readU8());
      const t1 = decodeTypeId(r.readU8());
      const types: readonly string[] | null = t0 ? (t1 ? [t0, t1] : [t0]) : null;
      const protectStreak = r.readU8();
      const mustRecharge = r.readBool();
      const confusionTurns = r.readU8();
      const attractSide = r.readI8() as -1 | 0 | 1;
      const attractSlot = r.readI8();
      const magnetRiseTurns = r.readU8();
      const lockOnTurns = r.readU8();
      const lockOnSide = r.readI8() as -1 | 0 | 1;
      const lockOnSlot = r.readI8();
      const stockpileLayers = r.readU8();
      const stockpileDef = r.readI8();
      const stockpileSpd = r.readI8();
      const powerTrick = r.readBool();

      const statMask = r.readU8();
      let statOverride: Partial<StaticStats> | null = null;
      if (statMask !== 0) {
        statOverride = {};
        if (statMask & (1 << 0)) statOverride.atk = r.readU16();
        if (statMask & (1 << 1)) statOverride.def = r.readU16();
        if (statMask & (1 << 2)) statOverride.spa = r.readU16();
        if (statMask & (1 << 3)) statOverride.spd = r.readU16();
        if (statMask & (1 << 4)) statOverride.spe = r.readU16();
      }

      const usedMovesMask = r.readU8();
      const imprison = r.readBool();
      const octolockSide = r.readI8() as -1 | 0 | 1;
      const octolockSlot = r.readI8();
      const uproarTurns = r.readU8();
      const encoreMoveIdx = r.readI8();
      const encoreTurns = r.readU8();
      const tauntTurns = r.readU8();
      const throatChopTurns = r.readU8();
      const choiceLockedMoveIdx = r.readI8();
      const disabledMoveIdx = r.readI8();
      const disabledTurns = r.readU8();
      const tormented = r.readBool();
      const leechSeedSlot = r.readI8();
      const yawnTurns = r.readU8();
      const cursed = r.readBool();
      const perishTurns = r.readU8();
      const trapped = r.readBool();
      const partialTrapTurns = r.readU8();
      const aquaRing = r.readBool();
      const ingrain = r.readBool();
      const smackedDown = r.readBool();
      const focusEnergy = r.readBool();
      const dragonCheer = r.readU8();
      const charged = r.readBool();
      const glaiveRush = r.readBool();
      const syrupBombTurns = r.readU8();
      const destinyBond = r.readBool();
      const noRetreatUsed = r.readBool();
      const timesAttacked = r.readU8();
      const lastMoveFailed = r.readBool();
      const chargingMoveIdx = r.readI8();
      const lockedMoveIdx = r.readI8();
      const lockedMoveDuration = r.readU8();
      const lockedMoveTrueDuration = r.readU8();
      const invulnerable = INVULN_IDS[r.readU8()] ?? '';
      const lastMoveIdx = r.readI8();
      const lastMoveId = lookup(r.readU64());
      const lastMoveUsedType = decodeTypeId(r.readU8()) ?? '';
      const slowStartTurns = r.readU8();
      const commanding = r.readBool();
      const commanded = r.readBool();
      const commandedSourceIdx = r.readI8();
      const activeTurns = r.readU8();

      pokemon.push({
        hp,
        hpDist,
        fainted,
        pp,
        status,
        statusTurns,
        boosts,
        itemActive,
        itemOverride,
        lastItemId,
        ateBerry,
        cudchewBerry,
        cudchewTurns,
        abilityActive,
        abilityOverride,
        gastroAcid,
        abilityUsed,
        megaEvolved,
        formeId,
        bondTriggered,
        illusionActive,
        transformed: null,
        savedPp: null,
        disguiseBusted,
        proteanUsed,
        flashFireActive,
        unburdenActive,
        substituteHp,
        types,
        protectStreak,
        protecting: false,
        protectKind: '',
        enduring: false,
        roosted: false,
        flinched: false,
        mustRecharge,
        confusionTurns,
        attractSide,
        attractSlot,
        magnetRiseTurns,
        lockOnTurns,
        lockOnSide,
        lockOnSlot,
        stockpileLayers,
        stockpileDef,
        stockpileSpd,
        powerTrick,
        statOverride,
        usedMovesMask,
        imprison,
        octolockSide,
        octolockSlot,
        uproarTurns,
        encoreMoveIdx,
        encoreTurns,
        tauntTurns,
        throatChopTurns,
        choiceLockedMoveIdx,
        disabledMoveIdx,
        disabledTurns,
        tormented,
        leechSeedSlot,
        yawnTurns,
        cursed,
        perishTurns,
        trapped,
        partialTrapTurns,
        aquaRing,
        ingrain,
        smackedDown,
        focusEnergy,
        dragonCheer,
        charged,
        glaiveRush,
        syrupBombTurns,
        destinyBond,
        noRetreatUsed,
        timesAttacked,
        lastMoveFailed,
        chargingMoveIdx,
        lockedMoveIdx,
        lockedMoveDuration,
        lockedMoveTrueDuration,
        invulnerable,
        lastMoveIdx,
        lastMoveId,
        lastMoveUsedType,
        slowStartTurns,
        commanding,
        commanded,
        commandedSourceIdx,
        activeTurns,
        movedThisTurn: false,
        switchedInThisTurn: false,
        helpingHandCount: 0,
        redirectKind: '',
        focusPunchReady: false,
        focusPunchLost: false,
        beakBlastHeating: false,
        electrified: false,
        emergencyExitTriggered: false,
        damagedThisTurn: 0,
        damagedCategory: '',
        damagedBySide: -1,
        damagedBySlot: -1,
        statLoweredThisTurn: false,
      });
    }

    sides.push({
      active,
      megaUsed,
      stealthRock,
      spikes,
      toxicSpikes,
      stickyWeb,
      tailwindTurns,
      reflectTurns,
      lightScreenTurns,
      auroraVeilTurns,
      safeguardTurns,
      wishTurns,
      wishHp,
      healingWish,
      futureMoves,
      wideGuard: false,
      quickGuard: false,
      roundUsedThisTurn: false,
      pokemon,
    });
  }

  const phaseKind = r.readU8();
  let phase: BattlePhase;
  if (phaseKind === 0) {
    phase = {kind: 'turn'};
  } else if (phaseKind === 1) {
    const psLen = r.readU8();
    const pendingSlots: PendingSwitchSlot[] = [];
    for (let i = 0; i < psLen; i++) {
      const side = r.readU8() as 0 | 1;
      const slot = r.readU8();
      const revive = r.readBool();
      const batonPass = r.readBool();
      const shedTailHp = r.readU16();
      pendingSlots.push({
        side,
        slot,
        ...(revive ? {revive: true} : {}),
        ...(batonPass ? {batonPass: true} : {}),
        ...(shedTailHp > 0 ? {shedTailHp} : {}),
      });
    }
    const raLen = r.readU8();
    const remainingActions: PendingQueuedAction[] = [];
    for (let i = 0; i < raLen; i++) {
      const side = r.readU8() as 0 | 1;
      const slot = r.readU8();
      const moveIndex = r.readI8();
      const mega = r.readBool();
      const ts = r.readI8();
      const tsl = r.readI8();
      const priority = r.readI8();
      const speed = r.readI32();
      const subOrder = r.readU8();
      remainingActions.push({
        side,
        action: {
          kind: 'move',
          slot,
          moveIndex,
          ...(mega ? {mega: true} : {}),
          ...(ts >= 0 ? {targetSide: ts as 0 | 1} : {}),
          ...(tsl >= 0 ? {targetSlot: tsl} : {}),
        },
        priority,
        speed,
        subOrder,
      });
    }
    const needsEndOfTurn = r.readBool();
    phase = {kind: 'switch', pendingSlots, remainingActions, needsEndOfTurn};
  } else if (phaseKind === 2) {
    phase = {kind: 'ended', winner: r.readU8() as 0 | 1 | 2};
  } else {
    throw new Error(`Invalid phase kind: ${phaseKind}`);
  }

  if (r.remaining() !== 0) {
    throw new Error(`Unexpected ${r.remaining()} trailing bytes in PersistentState`);
  }

  return {
    field,
    sides: [sides[0], sides[1]],
    phase,
  };
}

export function encodeSideAction(action: SideAction): Buffer {
  const w = new BinWriter(32);
  w.writeHeader(PAYLOAD_SIDE_ACTION);
  w.writeU8(action.length);
  for (const act of action) {
    if (act.kind === 'move') {
      w.writeU8(0);
      w.writeU8(act.slot);
      w.writeI8(act.moveIndex);
      w.writeBool(!!act.mega);
      w.writeI8(act.targetSide !== undefined ? act.targetSide : -1);
      w.writeI8(act.targetSlot !== undefined ? act.targetSlot : -1);
    } else if (act.kind === 'switch') {
      w.writeU8(1);
      w.writeU8(act.slot);
      w.writeU8(act.benchIndex);
    } else {
      w.writeU8(2);
      w.writeU8(act.slot);
    }
  }
  return w.finish();
}

/** Decode one length-prefixed `SideAction` body (no header, no list count). */
export function decodeSideActionBody(r: BinReader): SideAction {
  const slotCount = r.readU8();
  const sideAct: SideAction = [];
  for (let s = 0; s < slotCount; s++) {
    const kind = r.readU8();
    const slot = r.readU8();
    if (kind === 0) {
      const moveIndex = r.readI8();
      const mega = r.readBool();
      const ts = r.readI8();
      const tsl = r.readI8();
      sideAct.push({
        kind: 'move',
        slot,
        moveIndex,
        ...(mega ? {mega: true} : {}),
        ...(ts >= 0 ? {targetSide: ts as 0 | 1} : {}),
        ...(tsl >= 0 ? {targetSlot: tsl} : {}),
      });
    } else if (kind === 1) {
      const benchIndex = r.readU8();
      sideAct.push({kind: 'switch', slot, benchIndex});
    } else if (kind === 2) {
      sideAct.push({kind: 'pass', slot});
    } else {
      throw new Error(`Invalid slot action kind: ${kind}`);
    }
  }
  return sideAct;
}

export function decodeSideActionList(buf: Uint8Array): SideAction[] {
  const r = new BinReader(buf);
  r.readHeader(PAYLOAD_SIDE_ACTION_LIST);
  const listLen = r.readU16();
  const out: SideAction[] = [];
  for (let i = 0; i < listLen; i++) {
    out.push(decodeSideActionBody(r));
  }
  if (r.remaining() !== 0) {
    throw new Error(`Unexpected ${r.remaining()} trailing bytes in SideActionList`);
  }
  return out;
}
