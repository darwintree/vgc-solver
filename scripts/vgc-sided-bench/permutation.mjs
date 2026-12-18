import assert from 'node:assert/strict';
import {FeatureBit} from '../../dist/src/engine/types.js';

export const pair = [0, 1];
export const variants = ['base', 'players', 'slots', 'moves', 'players-slots',
  'players-moves', 'slots-moves', 'players-slots-moves'];

// The same slot map applies on each team, the same move map to each actor.
// A four-cycle exercises the inverse direction separately from the forward one.
export function plan(name) {
  assert(variants.includes(name));
  const factors = name.split('-');
  return {
    oldToNewSide: factors.includes('players') ? [1, 0] : pair,
    oldToNewSlot: factors.includes('slots') ? [1, 0] : pair,
    oldToNewMove: factors.includes('moves') ? [2, 0, 3, 1] : [0, 1, 2, 3],
  };
}

function reorder(values, map) {
  assert.equal(values.length, map.length);
  const result = [];
  for (const [i, v] of values.entries()) result[map[i]] = v;
  return result;
}

export function inverse(map) {
  const indices = map.map((_, i) => i);
  assert.deepEqual(map.toSorted((a, b) => a - b), indices, 'Not a permutation');
  return reorder(indices, map);
}

export function reversePlan({oldToNewSide, oldToNewSlot, oldToNewMove}) {
  return {oldToNewSide: inverse(oldToNewSide), oldToNewSlot: inverse(oldToNewSlot),
    oldToNewMove: inverse(oldToNewMove)};
}

export function permuteContext(ctx, {oldToNewSide: side, oldToNewSlot: slot, oldToNewMove: move}) {
  // This experiment excludes rules with side-specific move-history readers.
  assert.equal(ctx.featureMask & (FeatureBit.SIDE0_LAST_MOVE_IDX | FeatureBit.SIDE1_LAST_MOVE_IDX), 0);
  const sides = ctx.sides.map((s, i) => ({
    ...s, id: ctx.sides[side[i]].id,
    team: reorder(s.team.map(m => ({...m, moves: reorder(m.moves, move)})), slot),
  }));
  return {...ctx, sides: reorder(sides, side),
    trackSpaBoost: reorder(ctx.trackSpaBoost, side), trackSpdBoost: reorder(ctx.trackSpdBoost, side)};
}

function mapped(index, map) {
  if (index < 0) return index;
  assert(Number.isInteger(map[index]));
  return map[index];
}

export function permuteState(state, {oldToNewSide: side, oldToNewSlot: slot, oldToNewMove: move}) {
  const copy = structuredClone(state);
  assert(['turn', 'ended'].includes(copy.phase.kind), 'Unsupported pending switch');
  if (copy.phase.kind === 'ended' && copy.phase.winner !== 2) copy.phase.winner = side[copy.phase.winner];
  copy.sides = reorder(copy.sides, side);
  for (const team of copy.sides) {
    // Team positions and occupied field positions move together.
    team.active = reorder(team.active.map(i => mapped(i, slot)), slot);
    for (const key of ['pokemon', 'wishTurns', 'wishHp', 'healingWish', 'futureMoves']) {
      team[key] = reorder(team[key], slot);
    }
    assert(team.futureMoves.every(x => x === null), 'Unsupported future move');
    for (const p of team.pokemon) {
      assert(!p.transformed && !p.savedPp);
      for (const field of ['attractSide', 'lockOnSide', 'octolockSide', 'damagedBySide',
        'leechSeedSlot', 'commandedSourceIdx']) {
        assert.equal(p[field], -1, 'Unsupported link ' + field);
      }
      p.pp = reorder(p.pp, move);
      for (const field of ['lastMoveIdx', 'encoreMoveIdx', 'choiceLockedMoveIdx',
        'disabledMoveIdx', 'chargingMoveIdx', 'lockedMoveIdx']) {
        p[field] = mapped(p[field], move);
      }
      assert(p.usedMovesMask >= 0 && p.usedMovesMask < (1 << move.length));
      p.usedMovesMask = move.reduce((mask, j, i) => mask | ((p.usedMovesMask >> i & 1) << j), 0);
    }
  }
  return copy;
}

export function permuteAction(slots, {oldToNewSide: side, oldToNewSlot: slot, oldToNewMove: move}) {
  return reorder(slots.map((a, i) => {
    assert(a.kind === 'move' && a.slot === i && !a.mega && a.moveIndex >= 0);
    const b = {...a, slot: slot[i], moveIndex: mapped(a.moveIndex, move)};
    if (a.targetSide !== undefined) {
      b.targetSide = side[a.targetSide];
      b.targetSlot = slot[a.targetSlot];
    }
    return b;
  }), slot);
}

// Identity uses original actor and target coordinates, even for an ally aim.
// Move IDs come from the actual permuted static context, independently of the
// numeric move map used by permuteAction.
export function actionKey(ctx, s, slots, back) {
  const actor = (i, j) => 'p' + (back.oldToNewSide[i] + 1) + '.' + back.oldToNewSlot[j];
  return slots.map(a => {
    const mon = ctx.sides[s].team[a.slot];
    const move = mon.moves[a.moveIndex];
    const self = move.target === 'self';
    assert.equal(a.targetSide === undefined, self);
    assert.equal(a.targetSlot === undefined, self);
    const aim = self ? actor(s, a.slot) : actor(a.targetSide, a.targetSlot);
    return [actor(s, a.slot), move.id, aim].join('/');
  }).sort().join('|');
}
