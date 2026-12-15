//! Pure stateless concurrent-ready native battle engine.
//!
//! Public entrypoints:
//! - `check_admission`: fail-closed admission check against M1 implemented mechanics
//! - `legal_side_actions`: exact legal actions generator matching `src/engine/state.ts`
//! - `terminal_utility`: terminal payoff (`+1.0` p1 win, `-1.0` p2 win, `0.0` draw, `None` ongoing)
//! - `step_battle`: lock-free single-pass branching turn simulator using thread-local `&mut TurnScratch`

pub mod action_order;
pub mod actions;
mod berries;
pub mod branch;
pub mod damage;
pub mod effects;
pub mod hit;
pub mod invariance;
pub mod move_exec;
pub mod residual;
pub mod speed;
pub mod status_moves;
pub mod switch;
pub mod turn;

#[cfg(test)]
mod tests;

use crate::context::{
    ability_flag, AbilitySpec, AdmissionReport, ItemArchetype, MoveSpecialKind, StaticContext,
};
use crate::state::{BattlePhase, PersistentState, SideAction, TurnScratch};

pub use action_order::sort_legal_actions;
pub use invariance::{compute_equivalent_actions, ActionObservation};
pub use turn::{legal_side_actions, step_battle, step_battle_dist};

/// Single discrete outcome produced by `step_battle`.
#[derive(Debug, Clone)]
pub struct StepOutcome {
    pub prob: f64,
    pub terminal: Option<f64>,
    pub state: PersistentState,
}

/// Outcomes keep their absolute weights. Any discarded probability is
/// unknown and contributes [-remaining_mass, +remaining_mass] to utility.
#[derive(Debug, Clone)]
pub struct StepResult {
    pub outcomes: Vec<StepOutcome>,
    pub remaining_mass: f64,
    pub branches_evaluated: u32,
    pub obs: ActionObservation,
}

#[inline]
pub fn terminal_utility(state: &PersistentState) -> Option<f64> {
    match state.phase {
        BattlePhase::Ended { winner: 0 } => Some(1.0),
        BattlePhase::Ended { winner: 1 } => Some(-1.0),
        BattlePhase::Ended { .. } => Some(0.0),
        _ => None,
    }
}

/// Ability flags not yet implemented in M1 (strictly fail-closed).
const UNSUPPORTED_ABILITY_FLAGS: &[usize] = &[
    ability_flag::TRACE,
    ability_flag::RECEIVER,
    ability_flag::MUMMY,
    ability_flag::WANDERING_SPIRIT,
    ability_flag::IMPOSTER,
    ability_flag::COMMANDER,
    ability_flag::COSTAR,
    ability_flag::MAGICIAN,
    ability_flag::PICKPOCKET,
    ability_flag::SYMBIOSIS,
    ability_flag::HARVEST,
    ability_flag::CUD_CHEW,
    ability_flag::GLUTTONY,
    ability_flag::ZERO_TO_HERO,
    ability_flag::ICE_FACE,
    ability_flag::SHIELDS_DOWN,
    ability_flag::STANCE_CHANGE,
    ability_flag::FORECAST,
    ability_flag::HUNGER_SWITCH,
    ability_flag::GULP_MISSILE,
    ability_flag::MIMICRY,
    ability_flag::BATTLE_BOND,
    ability_flag::ILLUSION,
    ability_flag::CUTE_CHARM,
    ability_flag::MOODY,
];

fn is_ability_admitted(ab: &AbilitySpec) -> Result<(), String> {
    if !ab.supported {
        return Err(format!("Unsupported ability (hash={:#x})", ab.id_hash));
    }
    for &bit in UNSUPPORTED_ABILITY_FLAGS {
        if ab.has_flag(bit) {
            return Err(format!(
                "M1-deferred ability flag {} (hash={:#x})",
                bit, ab.id_hash
            ));
        }
    }
    Ok(())
}

fn is_item_archetype_admitted(arch: ItemArchetype) -> bool {
    matches!(
        arch,
        ItemArchetype::None
            | ItemArchetype::MegaStone
            | ItemArchetype::TypeBoost
            | ItemArchetype::ResistBerry
            | ItemArchetype::StatusBerry
            | ItemArchetype::TerrainSeed
            | ItemArchetype::WeatherRock
            | ItemArchetype::TerrainExtender
            | ItemArchetype::LightClay
            | ItemArchetype::LifeOrb
            | ItemArchetype::FocusSash
            | ItemArchetype::SitrusBerry
            | ItemArchetype::OranBerry
            | ItemArchetype::Leftovers
            | ItemArchetype::ChoiceScarf
            | ItemArchetype::ChoiceBand
            | ItemArchetype::ChoiceSpecs
            | ItemArchetype::AssaultVest
            | ItemArchetype::RockyHelmet
            | ItemArchetype::AirBalloon
            | ItemArchetype::ScopeLens
            | ItemArchetype::ExpertBelt
            | ItemArchetype::MuscleBand
            | ItemArchetype::WiseGlasses
            | ItemArchetype::WideLens
            | ItemArchetype::WhiteHerb
            | ItemArchetype::BigRoot
            | ItemArchetype::BrightPowder
            | ItemArchetype::NormalGem
            | ItemArchetype::IronBall
            | ItemArchetype::LightBall
            | ItemArchetype::ShedShell
            | ItemArchetype::SafetyGoggles
            | ItemArchetype::PowerHerb
            | ItemArchetype::AdrenalineOrb
            | ItemArchetype::FlameOrb
            | ItemArchetype::ToxicOrb
            | ItemArchetype::WeaknessPolicy
    )
}

fn is_move_special_kind_admitted(sk: MoveSpecialKind) -> bool {
    use MoveSpecialKind as M;
    matches!(
        sk,
        M::Standard
            | M::Struggle
            | M::Protect
            | M::SpikyShield
            | M::KingsShield
            | M::BanefulBunker
            | M::WideGuard
            | M::QuickGuard
            | M::Endure
            | M::SuckerPunch
            | M::UpperHand
            | M::FakeOut
            | M::KnockOff
            | M::Encore
            | M::Taunt
            | M::Substitute
            | M::ThroatChop
            | M::CuresBurn
            | M::HealHalf
            | M::Roost
            | M::HealWeather
            | M::Rest
            | M::Facade
            | M::Hex
            | M::Venoshock
            | M::Acrobatics
            | M::BodyPress
            | M::FoulPlay
            | M::Psyshock
            | M::HpScaledBp
            | M::StoredPower
            | M::Brine
            | M::WeatherBall
            | M::TerrainPulse
            | M::ExpandingForce
            | M::RisingVoltage
            | M::WeightTarget
            | M::WeightRatio
            | M::GyroBall
            | M::ElectroBall
            | M::Flail
            | M::HardPress
            | M::CrushGrip
            | M::LastRespects
            | M::RageFist
            | M::Payback
            | M::Avalanche
            | M::Assurance
            | M::LashOut
            | M::StompingTantrum
            | M::TripleAxel
            | M::FickleBeam
            | M::GravApple
            | M::FreezeDry
            | M::FlyingPress
            | M::WeatherAccRain
            | M::WeatherAccSnow
            | M::GrassyGlide
            | M::CrashRecoil
            | M::SteelBeam
            | M::Ohko
            | M::Counter
            | M::MirrorCoat
            | M::MetalBurst
            | M::HalfHp
            | M::Endeavor
            | M::FinalGambit
            | M::SelfKo
            | M::ScreenBreak
            | M::Feint
            | M::ClearSmog
            | M::Haze
            | M::Curse
            | M::BellyDrum
            | M::ClangorousSoul
            | M::NoRetreat
            | M::BurnUp
            | M::DoubleShock
            | M::GlaiveRush
            | M::SyrupBomb
            | M::FellStinger
            | M::CeaselessEdge
            | M::StoneAxe
            | M::IceSpinner
            | M::SteelRoller
            | M::Poltergeist
            | M::PollenPuff
            | M::HealPulse
            | M::HealBell
            | M::StrengthSap
            | M::PainSplit
            | M::Disable
            | M::Torment
            | M::PerishSong
            | M::DestinyBond
            | M::CourtChange
            | M::CorrosiveGas
            | M::Soak
            | M::MagicPowder
            | M::TrickOrTreat
            | M::ForestsCurse
            | M::TopsyTurvy
            | M::PsychUp
            | M::PowerSwap
            | M::GuardSwap
            | M::SpeedSwap
            | M::Spite
            | M::TrapTarget
            | M::PartialTrap
            | M::FocusEnergy
            | M::DragonCheer
            | M::Charge
            | M::AquaRing
            | M::Ingrain
            | M::SmackDown
            | M::Safeguard
            | M::Gravity
            | M::FairyLock
            | M::MagicRoom
            | M::WonderRoom
            | M::Wish
            | M::FutureSight
            | M::SolarBeam
            | M::MeteorBeam
            | M::ElectroShot
            | M::TwoTurnInvuln
            | M::SkyAttack
            | M::AllySwitch
            | M::AfterYou
            | M::Quash
            | M::StealthRock
            | M::Spikes
            | M::ToxicSpikes
            | M::StickyWeb
            | M::HazardClearSelf
            | M::Defog
            | M::TidyUp
            | M::Reflect
            | M::LightScreen
            | M::AuroraVeil
            | M::Tailwind
            | M::TrickRoom
            | M::SetWeather
            | M::SetTerrain
            | M::ForceSwitch
            | M::PartingShot
            | M::ChillyReception
            | M::HelpingHand
            | M::Redirect
            | M::TriAttack
            | M::LeechSeed
            | M::Yawn
            | M::GastroAcid
            | M::Snore
            | M::RagingBull
            | M::MagnetRise
            | M::LockOn
            | M::PowerTrick
            | M::PowerShift
            | M::PowerSplit
            | M::GuardSplit
            | M::Imprison
    )
}

/// Fail-closed M1 admission check. Never admits an unimplemented mechanic.
pub fn check_admission(ctx: &StaticContext) -> AdmissionReport {
    if ctx.active_count != 1 && ctx.active_count != 2 {
        return AdmissionReport {
            supported: false,
            reason: format!("Unsupported active_count: {}", ctx.active_count),
        };
    }
    for (s_idx, side) in ctx.sides.iter().enumerate() {
        if side.team.is_empty() || side.team.len() > 6 {
            return AdmissionReport {
                supported: false,
                reason: format!("Invalid team size {} on side {}", side.team.len(), s_idx),
            };
        }
        for (p_idx, poke) in side.team.iter().enumerate() {
            if !poke.alt_formes.is_empty() {
                return AdmissionReport {
                    supported: false,
                    reason: format!("M1-deferred alt_formes on side {} slot {}", s_idx, p_idx),
                };
            }
            if let Err(e) = is_ability_admitted(&poke.ability_spec) {
                return AdmissionReport {
                    supported: false,
                    reason: format!("{} (side {} slot {})", e, s_idx, p_idx),
                };
            }
            if let Some(ref mf) = poke.mega_forme {
                if let Err(e) = is_ability_admitted(&mf.ability_spec) {
                    return AdmissionReport {
                        supported: false,
                        reason: format!("{} (mega, side {} slot {})", e, s_idx, p_idx),
                    };
                }
            }
            if !poke.item_spec.supported {
                return AdmissionReport {
                    supported: false,
                    reason: format!(
                        "Unsupported item (hash={:#x}) on side {} slot {}",
                        poke.item_spec.id_hash, s_idx, p_idx
                    ),
                };
            }
            if !is_item_archetype_admitted(poke.item_spec.archetype) {
                return AdmissionReport {
                    supported: false,
                    reason: format!(
                        "M1-deferred item archetype {:?} on side {} slot {}",
                        poke.item_spec.archetype, s_idx, p_idx
                    ),
                };
            }
            for (m_idx, mv) in poke.moves.iter().enumerate() {
                if !is_move_special_kind_admitted(mv.special_kind) {
                    return AdmissionReport {
                        supported: false,
                        reason: format!(
                            "M1-deferred move special_kind {:?} (side {} slot {} move {})",
                            mv.special_kind, s_idx, p_idx, m_idx
                        ),
                    };
                }
            }
        }
    }

    AdmissionReport {
        supported: true,
        reason: String::new(),
    }
}

/// Convenience helper for benchmarking: executes `step_battle` with a provided scratch.
#[inline]
pub fn step_battle_with_scratch(
    ctx: &StaticContext,
    state: &PersistentState,
    a1: &SideAction,
    a2: &SideAction,
    scratch: &mut TurnScratch,
) -> StepResult {
    step_battle(ctx, state, a1, a2, scratch)
}
