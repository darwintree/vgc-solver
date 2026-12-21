//! Immutable static battle context (`StaticContext`) shared via `Arc<StaticContext>`
//! across worker threads. Contains zero `String` allocations on hot paths.

/// Deterministic 64-bit FNV-1a hash matching `hashId` in `src/native/codec.ts`.
pub const fn fnv1a_id(s: &[u8]) -> u64 {
    if s.is_empty() {
        return 0;
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < s.len() {
        h ^= s[i] as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        i += 1;
    }
    if h == 0 {
        1
    } else {
        h
    }
}

/// Compile-time FNV-1a hashes for specific move, species, and item IDs referenced by engine rules.
pub mod id_hash {
    use super::fnv1a_id;

    pub const STRUGGLE: u64 = fnv1a_id(b"struggle");
    pub const DIRE_CLAW: u64 = fnv1a_id(b"direclaw");
    pub const EARTHQUAKE: u64 = fnv1a_id(b"earthquake");
    pub const BULLDOZE: u64 = fnv1a_id(b"bulldoze");
    pub const SACRED_SWORD: u64 = fnv1a_id(b"sacredsword");
    pub const DARKEST_LARIAT: u64 = fnv1a_id(b"darkestlariat");
    pub const CHIP_AWAY: u64 = fnv1a_id(b"chipaway");
    pub const MISTY_EXPLOSION: u64 = fnv1a_id(b"mistyexplosion");
    pub const TECHNO_BLAST: u64 = fnv1a_id(b"technoblast");
    pub const WEATHER_BALL: u64 = fnv1a_id(b"weatherball");
    pub const TERRAIN_PULSE: u64 = fnv1a_id(b"terrainpulse");
    pub const TOXIC: u64 = fnv1a_id(b"toxic");
    pub const RAGE_POWDER: u64 = fnv1a_id(b"ragepowder");
    pub const JAW_LOCK: u64 = fnv1a_id(b"jawlock");
    pub const SHORE_UP: u64 = fnv1a_id(b"shoreup");
    pub const PHANTOM_FORCE: u64 = fnv1a_id(b"phantomforce");
    pub const FLY: u64 = fnv1a_id(b"fly");
    pub const BOUNCE: u64 = fnv1a_id(b"bounce");
    pub const DIG: u64 = fnv1a_id(b"dig");
    pub const DIVE: u64 = fnv1a_id(b"dive");
    pub const THUNDER: u64 = fnv1a_id(b"thunder");
    pub const HURRICANE: u64 = fnv1a_id(b"hurricane");
    pub const SMACK_DOWN: u64 = fnv1a_id(b"smackdown");
    pub const SURF: u64 = fnv1a_id(b"surf");
    pub const SHEER_COLD: u64 = fnv1a_id(b"sheercold");
    pub const ME_FIRST: u64 = fnv1a_id(b"mefirst");
    pub const LAST_RESORT: u64 = fnv1a_id(b"lastresort");
    pub const UPROAR: u64 = fnv1a_id(b"uproar");
    pub const FLASH_FIRE: u64 = fnv1a_id(b"flashfire");
    pub const SLOW_START: u64 = fnv1a_id(b"slowstart");
    pub const SIMPLE: u64 = fnv1a_id(b"simple");
    pub const PIKACHU: u64 = fnv1a_id(b"pikachu");
    pub const TAUROS_PALDEA_COMBAT: u64 = fnv1a_id(b"taurospaldeacombat");
    pub const TAUROS_PALDEA_BLAZE: u64 = fnv1a_id(b"taurospaldeablaze");
    pub const TAUROS_PALDEA_AQUA: u64 = fnv1a_id(b"taurospaldeaaqua");
    pub const MORPEKO_HANGRY: u64 = fnv1a_id(b"morpekohangry");
    pub const IRON_BALL: u64 = fnv1a_id(b"ironball");
    pub const AIR_BALLOON: u64 = fnv1a_id(b"airballoon");
    pub const SHED_SHELL: u64 = fnv1a_id(b"shedshell");
}

/// Feature reader bitmask matching `FeatureBit` in `src/engine/types.ts`.
pub mod feature_bit {
    pub const NONE: u64 = 0;
    pub const LAST_MOVE: u64 = 1 << 0;
    pub const TIMES_ATTACKED: u64 = 1 << 1;
    pub const PROTECT_STALL: u64 = 1 << 2;
    pub const ENCORE: u64 = 1 << 3;
    pub const DISGUISE: u64 = 1 << 4;
    pub const STAMINA: u64 = 1 << 5;
    pub const PINCH_ABILITY: u64 = 1 << 6;
    pub const ROUGH_SKIN: u64 = 1 << 7;
    pub const FOCUS_SASH: u64 = 1 << 8;
    pub const SITRUS_BERRY: u64 = 1 << 9;
    pub const LIFE_ORB: u64 = 1 << 10;
    pub const LEFTOVERS: u64 = 1 << 11;
    pub const STEALTH_ROCK: u64 = 1 << 12;
    pub const DEFIANT: u64 = 1 << 13;
    pub const RECHARGE: u64 = 1 << 14;
    pub const PIVOT: u64 = 1 << 15;
    pub const SOUNDPROOF: u64 = 1 << 16;
    pub const LIGHTNING_ROD: u64 = 1 << 17;
    pub const INTIMIDATE: u64 = 1 << 18;
    pub const MEGA: u64 = 1 << 19;
    pub const SUBSTITUTE: u64 = 1 << 20;
    pub const TAUNT: u64 = 1 << 21;
    pub const CHOICE_LOCK: u64 = 1 << 22;
    pub const FIELD_LAST_MOVE: u64 = 1 << 23;
    pub const LAST_MOVE_ID: u64 = 1 << 24;
    pub const LAST_MOVE_FAILED: u64 = 1 << 25;
    pub const LAST_ITEM: u64 = 1 << 26;
    pub const ATE_BERRY: u64 = 1 << 27;
    pub const SIDE0_LAST_MOVE_IDX: u64 = 1 << 28;
    pub const SIDE1_LAST_MOVE_IDX: u64 = 1 << 29;
    pub const HAZARDS: u64 = 1 << 30;
}

/// 18 standard Pokemon types plus `None = 18`.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TypeId {
    Normal = 0,
    Fire = 1,
    Water = 2,
    Electric = 3,
    Grass = 4,
    Ice = 5,
    Fighting = 6,
    Poison = 7,
    Ground = 8,
    Flying = 9,
    Psychic = 10,
    Bug = 11,
    Rock = 12,
    Ghost = 13,
    Dragon = 14,
    Dark = 15,
    Steel = 16,
    Fairy = 17,
    #[default]
    None = 18,
}

impl TypeId {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Normal),
            1 => Some(Self::Fire),
            2 => Some(Self::Water),
            3 => Some(Self::Electric),
            4 => Some(Self::Grass),
            5 => Some(Self::Ice),
            6 => Some(Self::Fighting),
            7 => Some(Self::Poison),
            8 => Some(Self::Ground),
            9 => Some(Self::Flying),
            10 => Some(Self::Psychic),
            11 => Some(Self::Bug),
            12 => Some(Self::Rock),
            13 => Some(Self::Ghost),
            14 => Some(Self::Dragon),
            15 => Some(Self::Dark),
            16 => Some(Self::Steel),
            17 => Some(Self::Fairy),
            18 => Some(Self::None),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StatusId {
    #[default]
    None = 0,
    Par = 1,
    Brn = 2,
    Psn = 3,
    Tox = 4,
    Slp = 5,
    Frz = 6,
}

impl StatusId {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::Par),
            2 => Some(Self::Brn),
            3 => Some(Self::Psn),
            4 => Some(Self::Tox),
            5 => Some(Self::Slp),
            6 => Some(Self::Frz),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WeatherId {
    #[default]
    None = 0,
    Sun = 1,
    Rain = 2,
    Sand = 3,
    Snow = 4,
}

impl WeatherId {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::Sun),
            2 => Some(Self::Rain),
            3 => Some(Self::Sand),
            4 => Some(Self::Snow),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TerrainId {
    #[default]
    None = 0,
    Electric = 1,
    Grassy = 2,
    Misty = 3,
    Psychic = 4,
}

impl TerrainId {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::Electric),
            2 => Some(Self::Grassy),
            3 => Some(Self::Misty),
            4 => Some(Self::Psychic),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GameType {
    Singles = 0,
    Doubles = 1,
}

impl GameType {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Singles),
            1 => Some(Self::Doubles),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RulesetId {
    Champions = 0,
    Gen9 = 1,
}

impl RulesetId {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Champions),
            1 => Some(Self::Gen9),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RulesetConfig {
    pub id: RulesetId,
    pub paralysis_chance: f64,
    pub sleep_duration_count: u8,
    pub sleep_durations: [(u8, f64); 4],
    pub freeze_thaw_chance: f64,
    pub freeze_max_turns: u8,
    pub trick_room_negates_speed: bool,
    pub mega_evolution_enabled: bool,
    pub protect_bypass_multiplier: f64,
    pub healer_chance: f64,
    pub flash_fire_persists_on_ability_change: bool,
    pub stalwart_bypasses_sub: bool,
    pub toxic_boost_multiplier: f64,
    pub last_resort_disables_in_selection: bool,
    pub commander_redirects_attacks: bool,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MoveCategory {
    Physical = 0,
    Special = 1,
    Status = 2,
}

impl MoveCategory {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Physical),
            1 => Some(Self::Special),
            2 => Some(Self::Status),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MoveTargetType {
    Normal = 0,
    SelfTarget = 1,
    AllAdjacentFoes = 2,
    AllAdjacent = 3,
    FoeSide = 4,
    AllySide = 5,
    AdjacentAlly = 6,
    AdjacentAllyOrSelf = 7,
    AdjacentFoe = 8,
    RandomNormal = 9,
    Scripted = 10,
    Any = 11,
}

impl MoveTargetType {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Normal),
            1 => Some(Self::SelfTarget),
            2 => Some(Self::AllAdjacentFoes),
            3 => Some(Self::AllAdjacent),
            4 => Some(Self::FoeSide),
            5 => Some(Self::AllySide),
            6 => Some(Self::AdjacentAlly),
            7 => Some(Self::AdjacentAllyOrSelf),
            8 => Some(Self::AdjacentFoe),
            9 => Some(Self::RandomNormal),
            10 => Some(Self::Scripted),
            11 => Some(Self::Any),
            _ => None,
        }
    }
}

/// Complete `MoveSpecialKind` enum matching `src/engine/types.ts` 1-to-1.
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MoveSpecialKind {
    Standard = 0,
    Struggle = 1,
    Protect = 2,
    SpikyShield = 3,
    KingsShield = 4,
    BanefulBunker = 5,
    WideGuard = 6,
    QuickGuard = 7,
    Endure = 8,
    SuckerPunch = 9,
    UpperHand = 10,
    FakeOut = 11,
    KnockOff = 12,
    Encore = 13,
    Taunt = 14,
    Substitute = 15,
    ThroatChop = 16,
    CuresBurn = 17,
    HealHalf = 18,
    Roost = 19,
    HealWeather = 20,
    Rest = 21,
    Facade = 22,
    Hex = 23,
    Venoshock = 24,
    Acrobatics = 25,
    BodyPress = 26,
    FoulPlay = 27,
    Psyshock = 28,
    HpScaledBp = 29,
    StoredPower = 30,
    Brine = 31,
    WeatherBall = 32,
    TerrainPulse = 33,
    ExpandingForce = 34,
    RisingVoltage = 35,
    WeightTarget = 36,
    WeightRatio = 37,
    GyroBall = 38,
    ElectroBall = 39,
    Flail = 40,
    HardPress = 41,
    LastRespects = 42,
    RageFist = 43,
    Payback = 44,
    Avalanche = 45,
    Assurance = 46,
    LashOut = 47,
    StompingTantrum = 48,
    TripleAxel = 49,
    FickleBeam = 50,
    GravApple = 51,
    FreezeDry = 52,
    FlyingPress = 53,
    WeatherAccRain = 54,
    WeatherAccSnow = 55,
    GrassyGlide = 56,
    CrashRecoil = 57,
    SteelBeam = 58,
    Ohko = 59,
    Counter = 60,
    MirrorCoat = 61,
    MetalBurst = 62,
    HalfHp = 63,
    Endeavor = 64,
    FinalGambit = 65,
    SelfKo = 66,
    ScreenBreak = 67,
    Feint = 68,
    ClearSmog = 69,
    Haze = 70,
    Curse = 71,
    BellyDrum = 72,
    ClangorousSoul = 73,
    NoRetreat = 74,
    BurnUp = 75,
    DoubleShock = 76,
    GlaiveRush = 77,
    SyrupBomb = 78,
    FellStinger = 79,
    CeaselessEdge = 80,
    StoneAxe = 81,
    IceSpinner = 82,
    SteelRoller = 83,
    Poltergeist = 84,
    PollenPuff = 85,
    HealPulse = 86,
    HealBell = 87,
    StrengthSap = 88,
    PainSplit = 89,
    Disable = 90,
    Torment = 91,
    PerishSong = 92,
    DestinyBond = 93,
    CourtChange = 94,
    CorrosiveGas = 95,
    Soak = 96,
    MagicPowder = 97,
    TrickOrTreat = 98,
    ForestsCurse = 99,
    TopsyTurvy = 100,
    PsychUp = 101,
    PowerSwap = 102,
    GuardSwap = 103,
    SpeedSwap = 104,
    Acupressure = 105,
    Spite = 106,
    TrapTarget = 107,
    PartialTrap = 108,
    FocusEnergy = 109,
    DragonCheer = 110,
    Charge = 111,
    AquaRing = 112,
    Ingrain = 113,
    SmackDown = 114,
    Safeguard = 115,
    Gravity = 116,
    FairyLock = 117,
    MagicRoom = 118,
    WonderRoom = 119,
    Wish = 120,
    FutureSight = 121,
    SolarBeam = 122,
    MeteorBeam = 123,
    ElectroShot = 124,
    TwoTurnInvuln = 125,
    SkyAttack = 126,
    AllySwitch = 127,
    AfterYou = 128,
    Quash = 129,
    StealthRock = 130,
    Spikes = 131,
    ToxicSpikes = 132,
    StickyWeb = 133,
    HazardClearSelf = 134,
    Defog = 135,
    TidyUp = 136,
    Reflect = 137,
    LightScreen = 138,
    AuroraVeil = 139,
    Tailwind = 140,
    TrickRoom = 141,
    SetWeather = 142,
    SetTerrain = 143,
    ForceSwitch = 144,
    PartingShot = 145,
    ChillyReception = 146,
    HelpingHand = 147,
    Redirect = 148,
    TriAttack = 149,
    LeechSeed = 150,
    Yawn = 151,
    Snore = 152,
    Belch = 153,
    LastResort = 154,
    Uproar = 155,
    FlinchOnlyTurn1 = 156,
    RagingBull = 157,
    BeakBlast = 158,
    Electrify = 159,
    Octolock = 160,
    PowerShift = 161,
    StuffCheeks = 162,
    StealItem = 163,
    Trick = 164,
    Attract = 165,
    AuraWheel = 166,
    BatonPass = 167,
    BeatUp = 168,
    StealBerry = 169,
    Copycat = 170,
    Entrainment = 171,
    Fling = 172,
    FocusPunch = 173,
    GastroAcid = 174,
    GuardSplit = 175,
    HealingWish = 176,
    Imprison = 177,
    Instruct = 178,
    LockOn = 179,
    MagneticFlux = 180,
    MagnetRise = 181,
    PowerSplit = 182,
    PowerTrick = 183,
    Recycle = 184,
    ReflectType = 185,
    RevivalBlessing = 186,
    RolePlay = 187,
    Round = 188,
    ShedTail = 189,
    ShellSideArm = 190,
    SimpleBeam = 191,
    SkillSwap = 192,
    SleepTalk = 193,
    SpitUp = 194,
    Stockpile = 195,
    Swallow = 196,
    Teatime = 197,
    Transform = 198,
    WorrySeed = 199,
    CrushGrip = 200,
    Conversion = 201,
    Conversion2 = 202,
    Doodle = 203,
    OrderUp = 204,
}

impl MoveSpecialKind {
    pub const MAX_DISCRIMINANT: u16 = 204;

    pub fn from_u16(v: u16) -> Option<Self> {
        if v <= Self::MAX_DISCRIMINANT {
            // SAFETY: MoveSpecialKind is #[repr(u16)] with contiguous discriminants 0..=204.
            Some(unsafe { std::mem::transmute::<u16, MoveSpecialKind>(v) })
        } else {
            None
        }
    }
}

/// Complete `ItemArchetype` enum matching `src/engine/effects/items.ts` 1-to-1.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ItemArchetype {
    #[default]
    None = 0,
    MegaStone = 1,
    TypeBoost = 2,
    ResistBerry = 3,
    StatusBerry = 4,
    TerrainSeed = 5,
    WeatherRock = 6,
    TerrainExtender = 7,
    LightClay = 8,
    LifeOrb = 9,
    FocusSash = 10,
    FocusBand = 11,
    SitrusBerry = 12,
    OranBerry = 13,
    Leftovers = 14,
    ChoiceScarf = 15,
    RockyHelmet = 16,
    AirBalloon = 17,
    ScopeLens = 18,
    ExpertBelt = 19,
    MuscleBand = 20,
    WiseGlasses = 21,
    WideLens = 22,
    ZoomLens = 23,
    WhiteHerb = 24,
    EjectButton = 25,
    RedCard = 26,
    LeppaBerry = 27,
    ShellBell = 28,
    BigRoot = 29,
    BrightPowder = 30,
    QuickClaw = 31,
    KingsRock = 32,
    Metronome = 33,
    NormalGem = 34,
    IronBall = 35,
    LightBall = 36,
    Leek = 37,
    MentalHerb = 38,
    ShedShell = 39,
    BindingBand = 40,
    SafetyGoggles = 41,
    PowerHerb = 42,
    AdrenalineOrb = 43,
    AssaultVest = 44,
    ChoiceBand = 45,
    ChoiceSpecs = 46,
    FlameOrb = 47,
    MirrorHerb = 48,
    ToxicOrb = 49,
    WeaknessPolicy = 50,
}

impl ItemArchetype {
    pub const MAX_DISCRIMINANT: u8 = 50;

    pub fn from_u8(v: u8) -> Option<Self> {
        if v <= Self::MAX_DISCRIMINANT {
            // SAFETY: ItemArchetype is #[repr(u8)] with contiguous discriminants 0..=50.
            Some(unsafe { std::mem::transmute::<u8, ItemArchetype>(v) })
        } else {
            None
        }
    }

    #[inline]
    pub fn is_choice(self) -> bool {
        matches!(
            self,
            ItemArchetype::ChoiceScarf | ItemArchetype::ChoiceBand | ItemArchetype::ChoiceSpecs
        )
    }
}

/// Bit positions for `AbilitySpec.flags` (`[u64; 3]` = 192 boolean capability flags).
/// Word 0: bits 0..63, Word 1: bits 64..127, Word 2: bits 128..191.
pub mod ability_flag {
    // Word 0 (0..63)
    pub const GRASS_PELT: usize = 0;
    pub const CLOUD_NINE: usize = 1;
    pub const LIQUID_VOICE: usize = 2;
    pub const IMMUNE_HEAL_QUARTER: usize = 3;
    pub const DRY_SKIN: usize = 4;
    pub const FLASH_FIRE: usize = 5;
    pub const SOUNDPROOF: usize = 6;
    pub const BULLETPROOF: usize = 7;
    pub const GOOD_AS_GOLD: usize = 8;
    pub const HUGE_POWER: usize = 9;
    pub const TOUGH_CLAWS: usize = 10;
    pub const TECHNICIAN: usize = 11;
    pub const SHEER_FORCE: usize = 12;
    pub const SHARPNESS: usize = 13;
    pub const STRONG_JAW: usize = 14;
    pub const IRON_FIST: usize = 15;
    pub const MEGA_LAUNCHER: usize = 16;
    pub const RECKLESS: usize = 17;
    pub const ADAPTABILITY: usize = 18;
    pub const TINTED_LENS: usize = 19;
    pub const SNIPER: usize = 20;
    pub const SAND_FORCE: usize = 21;
    pub const GUTS: usize = 22;
    pub const MARVEL_SCALE: usize = 23;
    pub const HUSTLE: usize = 24;
    pub const WATER_BUBBLE: usize = 25;
    pub const PUNK_ROCK: usize = 26;
    pub const MEGA_SOL: usize = 27;
    pub const ANALYTIC: usize = 28;
    pub const FAIRY_AURA: usize = 29;
    pub const STEELY_SPIRIT: usize = 30;
    pub const STAKEOUT: usize = 31;
    pub const SUPREME_OVERLORD: usize = 32;
    pub const PLUS_MINUS: usize = 33;
    pub const MERCILESS: usize = 34;
    pub const PARENTAL_BOND: usize = 35;
    pub const MULTISCALE: usize = 36;
    pub const TERA_SHELL: usize = 37;
    pub const AURA_GUARD: usize = 38;
    pub const FILTER: usize = 39;
    pub const THICK_FAT: usize = 40;
    pub const FUR_COAT: usize = 41;
    pub const FLUFFY: usize = 42;
    pub const ICE_SCALES: usize = 43;
    pub const HEATPROOF: usize = 44;
    pub const PURIFYING_SALT: usize = 45;
    pub const BATTLE_ARMOR: usize = 46;
    pub const SHIELD_DUST: usize = 47;
    pub const OVERCOAT: usize = 48;
    pub const MAGIC_GUARD: usize = 49;
    pub const UNAWARE: usize = 50;
    pub const FRIEND_GUARD: usize = 51;
    pub const TELEPATHY: usize = 52;
    pub const DAMP: usize = 53;
    pub const INTIMIDATE: usize = 54;
    pub const CURIOUS_MEDICINE: usize = 55;
    pub const HOSPITALITY: usize = 56;
    pub const SCREEN_CLEANER: usize = 57;
    pub const SUPERSWEET_SYRUP: usize = 58;
    pub const REGENERATOR: usize = 59;
    pub const NATURAL_CURE: usize = 60;
    pub const MOXIE: usize = 61;
    pub const EELEVATE: usize = 62;
    pub const DISGUISE: usize = 63;

    // Word 1 (64..127)
    pub const STURDY: usize = 64;
    pub const STAMINA: usize = 65;
    pub const ROUGH_SKIN: usize = 66;
    pub const AFTERMATH: usize = 67;
    pub const INNARDS_OUT: usize = 68;
    pub const EFFECT_SPORE: usize = 69;
    pub const GOOEY: usize = 70;
    pub const POISON_TOUCH: usize = 71;
    pub const STENCH: usize = 72;
    pub const SPICY_SPRAY: usize = 73;
    pub const ANGER_POINT: usize = 74;
    pub const ELECTROMORPHOSIS: usize = 75;
    pub const RATTLED: usize = 76;
    pub const THERMAL_EXCHANGE: usize = 77;
    pub const SAND_SPIT: usize = 78;
    pub const SEED_SOWER: usize = 79;
    pub const TOXIC_DEBRIS: usize = 80;
    pub const DEFIANT: usize = 81;
    pub const COMPETITIVE: usize = 82;
    pub const GUARD_DOG: usize = 83;
    pub const MIRROR_ARMOR: usize = 84;
    pub const OPPORTUNIST: usize = 85;
    pub const SYNCHRONIZE: usize = 86;
    pub const STEADFAST: usize = 87;
    pub const CLEAR_BODY: usize = 88;
    pub const HYPER_CUTTER: usize = 89;
    pub const BIG_PECKS: usize = 90;
    pub const INNER_FOCUS: usize = 91;
    pub const OBLIVIOUS: usize = 92;
    pub const OWN_TEMPO: usize = 93;
    pub const AROMA_VEIL: usize = 94;
    pub const FLOWER_VEIL: usize = 95;
    pub const SWEET_VEIL: usize = 96;
    pub const LEAF_GUARD: usize = 97;
    pub const CORROSION: usize = 98;
    pub const EARLY_BIRD: usize = 99;
    pub const CONTRARY: usize = 100;
    pub const PRANKSTER: usize = 101;
    pub const GALE_WINGS: usize = 102;
    pub const MOLD_BREAKER: usize = 103;
    pub const PROTECT_BYPASS_CONTACT: usize = 104;
    pub const INFILTRATOR: usize = 105;
    pub const COMPOUND_EYES: usize = 106;
    pub const NO_GUARD: usize = 107;
    pub const SERENE_GRACE: usize = 108;
    pub const SKILL_LINK: usize = 109;
    pub const SUPER_LUCK: usize = 110;
    pub const SPEED_BOOST: usize = 111;
    pub const PROTEAN: usize = 112;
    pub const ROCK_HEAD: usize = 113;
    pub const UNBURDEN: usize = 114;
    pub const WEAK_ARMOR: usize = 115;
    pub const JUSTIFIED: usize = 116;
    pub const BERSERK: usize = 117;
    pub const SCRAPPY: usize = 118;
    pub const PRIORITY_BLOCK: usize = 119;
    pub const MAGIC_BOUNCE: usize = 120;
    pub const PRESSURE: usize = 121;
    pub const HEALER: usize = 122;
    pub const HYDRATION: usize = 123;
    pub const SHED_SKIN: usize = 124;
    pub const HARVEST: usize = 125;
    pub const RAIN_DISH: usize = 126;
    pub const ICE_BODY: usize = 127;

    // Word 2 (128..191)
    pub const SOLAR_POWER: usize = 128;
    pub const POISON_HEAL: usize = 129;
    pub const QUICK_FEET: usize = 130;
    pub const LIGHT_METAL: usize = 131;
    pub const HEAVY_METAL: usize = 132;
    pub const LONG_REACH: usize = 133;
    pub const STICKY_HOLD: usize = 134;
    pub const SUCTION_CUPS: usize = 135;
    pub const KLUTZ: usize = 136;
    pub const UNNERVE: usize = 137;
    pub const CHEEK_POUCH: usize = 138;
    pub const RIPEN: usize = 139;
    pub const GLUTTONY: usize = 140;
    pub const LIQUID_OOZE: usize = 141;
    pub const SHADOW_TAG: usize = 142;
    pub const STALWART: usize = 143;
    pub const STALL: usize = 144;
    pub const QUICK_DRAW: usize = 145;
    pub const TANGLED_FEET: usize = 146;
    pub const RIVALRY: usize = 147;
    pub const CURSED_BODY: usize = 148;
    pub const CUTE_CHARM: usize = 149;
    pub const MOODY: usize = 150;
    pub const CUD_CHEW: usize = 151;
    pub const EMERGENCY_EXIT: usize = 152;
    pub const MIMICRY: usize = 153;
    pub const BATTLE_BOND: usize = 154;
    pub const MUMMY: usize = 155;
    pub const WANDERING_SPIRIT: usize = 156;
    pub const TRACE: usize = 157;
    pub const RECEIVER: usize = 158;
    pub const MAGICIAN: usize = 159;
    pub const PICKPOCKET: usize = 160;
    pub const SYMBIOSIS: usize = 161;
    pub const ILLUSION: usize = 162;
    pub const ZERO_TO_HERO: usize = 163;
    pub const ICE_FACE: usize = 164;
    pub const SHIELDS_DOWN: usize = 165;
    pub const STANCE_CHANGE: usize = 166;
    pub const FORECAST: usize = 167;
    pub const HUNGER_SWITCH: usize = 168;
    pub const GULP_MISSILE: usize = 169;
    pub const IMPOSTER: usize = 170;
    pub const TOXIC_BOOST: usize = 171;
    pub const WATER_COMPACTION: usize = 172;
    pub const DOWNLOAD: usize = 173;
    pub const SLOW_START: usize = 174;
    pub const COLOR_CHANGE: usize = 175;
    pub const COSTAR: usize = 176;
    pub const COMMANDER: usize = 177;
    pub const CURES_BURN_ON_START: usize = 178;
    pub const NO_OP_IN_BATTLE: usize = 179;
}

/// Flat numeric/bitflag representation of `CompiledAbilitySpec`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AbilitySpec {
    pub id_hash: u64,
    pub supported: bool,
    pub feature_bits: u64,
    pub opt_flags: u8,
    pub opt_hp_threshold: u8,
    pub sets_weather: WeatherId,
    pub sets_terrain: TerrainId,
    pub speed_double_weather: WeatherId,
    pub speed_double_terrain: TerrainId,
    pub evasion_weather: WeatherId,
    pub pinch_type: TypeId,
    pub offense_type_boost_type: TypeId,
    pub offense_type_boost_mult: f32,
    pub offense_type_boost_den: u16,
    pub ate_type: TypeId,
    pub immune_type: TypeId,
    pub immune_boost_stat: u8, // 0..6 = BoostStat, 255 = None
    pub immune_boost_stages: i8,
    pub embody_aspect_stat: u8, // 0..6 = BoostStat, 255 = None
    pub contact_status: StatusId,
    pub contact_status_chance: u8,
    pub status_immune: u8, // 0 = none, 1..6 = StatusId, 255 = all
    pub flags: [u64; 3],
}

impl AbilitySpec {
    #[inline]
    pub fn has_flag(&self, bit: usize) -> bool {
        let word = bit >> 6;
        let offset = bit & 63;
        word < 3 && ((self.flags[word] >> offset) & 1) != 0
    }
}

/// Flat numeric/bitflag representation of `CompiledItemSpec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemSpec {
    pub id_hash: u64,
    pub archetype: ItemArchetype,
    pub supported: bool,
    pub removable: bool,
    pub feature_bits: u64,
    pub opt_flags: u8,
    pub affected_type: TypeId,
    pub cures_status: u8, // 0 = none, 1..6 = StatusId, 7 = any, 8 = confusion
    pub seed_terrain: TerrainId,
    pub seed_stat: u8, // 0 = none, 1 = def, 2 = spd
    pub extended_weather: WeatherId,
    pub is_berry: bool,
    pub fling_power: u8,
    pub fling_status: StatusId,
    pub fling_volatile: u8, // 0 = none, 1 = flinch
}

/// Bitflags for `MoveSpec.flags`.
pub mod move_flag {
    pub const CONTACT: u32 = 1 << 0;
    pub const PROTECTABLE: u32 = 1 << 1;
    pub const SOUND: u32 = 1 << 2;
    pub const SLICING: u32 = 1 << 3;
    pub const BITE: u32 = 1 << 4;
    pub const PUNCH: u32 = 1 << 5;
    pub const PULSE: u32 = 1 << 6;
    pub const BULLET: u32 = 1 << 7;
    pub const POWDER: u32 = 1 << 8;
    pub const REFLECTABLE: u32 = 1 << 9;
    pub const BYPASS_SUB: u32 = 1 << 10;
    pub const FAIL_ENCORE: u32 = 1 << 11;
    pub const FAIL_COPYCAT: u32 = 1 << 12;
    pub const NO_SLEEP_TALK: u32 = 1 << 13;
    pub const FAIL_INSTRUCT: u32 = 1 << 14;
    pub const SELF_SWITCH: u32 = 1 << 15;
    pub const FORCE_SWITCH: u32 = 1 << 16;
    pub const RECHARGE: u32 = 1 << 17;
    pub const CURES_BURN: u32 = 1 << 18;
    pub const KNOCK_OFF: u32 = 1 << 19;
    pub const SUCKER_PUNCH: u32 = 1 << 20;
    pub const PROTECT: u32 = 1 << 21;
    pub const ENCORE: u32 = 1 << 22;
    pub const STEALTH_ROCK: u32 = 1 << 23;
    pub const SELF_LOCKED_MOVE: u32 = 1 << 24;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoveSecondarySpec {
    pub chance: u8,
    pub status: StatusId,
    pub volatile_status: u8, // 0 = none, 1 = flinch, 2 = confusion
    pub has_boosts: bool,
    pub boosts: [i8; 7],
    pub has_self_boosts: bool,
    pub self_boosts: [i8; 7],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveSpec {
    pub id_hash: u64,
    pub move_type: TypeId,
    pub category: MoveCategory,
    pub base_power: u16,
    pub accuracy: u8, // 0 = always hits (`true`), else 1..=100
    pub priority: i8,
    pub pp: u8,
    pub max_pp: u8,
    pub crit_ratio: u8,
    pub target: MoveTargetType,
    pub flags: u32,
    pub volatile_status: u8,   // 0 = none, 1 = confusion, 2 = flinch
    pub fixed_damage_kind: u8, // 0 = none, 1 = level, 2 = fixed_value
    pub fixed_damage_value: u16,
    pub multihit_min: u8, // 0 = not multihit
    pub multihit_max: u8,
    pub has_self_boosts: bool,
    pub self_boosts: [i8; 7],
    pub has_target_boosts: bool,
    pub target_boosts: [i8; 7],
    pub status_inflict: StatusId,
    pub secondaries: Vec<MoveSecondarySpec>,
    pub recoil_num: u8,
    pub recoil_den: u8,
    pub drain_num: u8,
    pub drain_den: u8,
    pub sets_weather: WeatherId,
    pub sets_terrain: TerrainId,
    pub special_kind: MoveSpecialKind,
    pub opt_hp_monotone: u8,
    pub opt_flags: u8,
}

impl MoveSpec {
    #[inline]
    pub(crate) const fn ignores_defense_and_evasion_stages(&self) -> bool {
        matches!(
            self.id_hash,
            id_hash::SACRED_SWORD | id_hash::DARKEST_LARIAT | id_hash::CHIP_AWAY
        )
    }

    /// The two random-status moves have a callback in the Dex. Their three
    /// mutually exclusive statuses cannot be encoded as independent effects.
    #[inline]
    pub fn has_secondary_effect(&self) -> bool {
        !self.secondaries.is_empty()
            || self.special_kind == MoveSpecialKind::TriAttack
            || self.id_hash == id_hash::DIRE_CLAW
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StaticStats {
    pub atk: u16,
    pub def: u16,
    pub spa: u16,
    pub spd: u16,
    pub spe: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StaticFormeData {
    pub species_id_hash: u64,
    pub types: [TypeId; 2],
    pub weight_hg: u16,
    pub stats: StaticStats,
    pub ability_spec: AbilitySpec,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StaticPokemonData {
    pub species_id_hash: u64,
    pub level: u8,
    pub gender: u8, // 0 = none, 1 = M, 2 = F
    pub base_atk: u16,
    pub base_types: [TypeId; 2],
    pub weight_hg: u16,
    pub max_hp: u16,
    pub stats: StaticStats,
    pub ability_spec: AbilitySpec,
    pub item_spec: ItemSpec,
    pub item_removable: bool,
    pub mega_forme: Option<StaticFormeData>,
    pub alt_formes: Vec<StaticFormeData>,
    pub moves: Vec<MoveSpec>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StaticSideData {
    pub team: Vec<StaticPokemonData>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StaticContext {
    pub ruleset: RulesetConfig,
    pub game_type: GameType,
    pub active_count: u8,
    pub trunc_bits: bool,
    pub feature_mask: u64,
    pub track_spa_boost: [bool; 2],
    pub track_spd_boost: [bool; 2],
    pub type_chart: [i8; 18 * 18],
    pub sides: [StaticSideData; 2],
    pub struggle_move: MoveSpec,
}

impl StaticContext {
    #[inline]
    pub fn type_effectiveness(&self, atk: TypeId, def: TypeId) -> i8 {
        let a = atk as usize;
        let d = def as usize;
        if a >= 18 || d >= 18 {
            return 0;
        }
        self.type_chart[a * 18 + d]
    }
}

/// Fail-closed native engine admission report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionReport {
    pub supported: bool,
    pub reason: String,
}

/// Fail-closed native engine admission check (delegates to `crate::engine::check_admission`).
pub fn check_admission(ctx: &StaticContext) -> AdmissionReport {
    crate::engine::check_admission(ctx)
}
