import {existsSync, mkdirSync, readFileSync, renameSync, statSync, writeFileSync} from 'node:fs';
import {serialize, deserialize} from 'node:v8';
import {deflateRawSync, inflateRawSync} from 'node:zlib';
import {randomUUID} from 'node:crypto';
import {join} from 'node:path';
import {ChanceLedger} from './chance-ledger.mjs';
import {canonicalizeBatch, createState, engineCompatibility, prepare, sha256} from './native-state.mjs';

const version = 8;
const read = path => JSON.parse(readFileSync(path, 'utf8'));

export function importW10(w10Path, battleOrPrepared) {
  const prepared = prepare(battleOrPrepared);
  const data = read(w10Path);
  if (data.compat !== prepared.compat) throw new Error('w10 engine compatibility mismatch');
  if (data.fingerprint !== prepared.fingerprint) throw new Error('w10 fingerprint mismatch');
  const root = createState(prepared);
  for (const side of ['p1Labels', 'p2Labels']) {
    const labels = data[side];
    if (!Array.isArray(labels) || new Set(labels).size !== labels.length ||
        labels.length !== root[side].length || root[side].some((s, i) => s !== labels[i])) {
      throw new Error('Ambiguous or mismatched ordered w10 ' + side);
    }
  }
  const {certifiedLower: l, certifiedUpper: u, L, U, y} = data;
  if (!Number.isFinite(l) || !Number.isFinite(u) || l < -1 || u > 1 || l > u || !Array.isArray(y)) {
    throw new Error('Invalid w10 certificate fields');
  }
  // The published numbers are metadata. Only the verified matrix witnesses count.
  root.merge({key: root.key, actions1: root.actions1, actions2: root.actions2, L, U, y}, true);
  root.solveFull();
  return root;
}

// A back-edge has no independent certificate. Keep its probability inside
// the original conditional partition, including any forced replacements.
export function deferChildren(edge, excluded) {
  if (!excluded.size) return edge;
  let changed = false;
  const rewrite = ({remainingMass, outcomes}) => ({
    remainingMass,
    outcomes: outcomes.map(o => {
      if (Object.hasOwn(o, 'forced')) return {probability: o.probability, forced: rewrite(o.forced)};
      if (Object.hasOwn(o, 'childKey') && excluded.has(o.childKey)) {
        changed = true;
        return {probability: o.probability, unresolved: true};
      }
      return o;
    }),
  });
  const partition = rewrite(edge.partition);
  return changed ? new ChanceLedger({...edge.toJSON(), ...partition}) : edge;
}

export class LedgerGraph {
  #parents = new Map();

  constructor(root) {
    this.root = root;
    this.states = new Map([[root.key, root]]);
    this.edges = new Map();
    this.attempts = new Map();
    this.plans = new Map();
    this.planDigests = new Map();
    this.widths = new Map();
  }

  // The entire restored graph is private until one bottom-up pass succeeds.
  static restore(root, states, edges, witnesses) {
    const graph = new LedgerGraph(root);
    graph.states = states;
    for (const edge of edges) graph.#publish(edge, {restoring: true});
    graph.#propagate(new Set(witnesses.keys()), states, graph.edges, game => game, witnesses);
    return graph;
  }

  guardEdge(edge) {
    ChanceLedger.assertOwned(edge);
    const {parentStateKey: key, row, col} = edge;
    const parent = this.states.get(key);
    if (!parent?.rows.includes(row) || !parent.cols.includes(col)) throw new Error('Invalid partition parent');
    // Include every incoming path to a shared state, even after a resume.
    const ancestors = new Set([key]);
    for (const ancestor of ancestors) {
      for (const parentKey of this.#parents.get(ancestor) ?? []) ancestors.add(parentKey);
    }
    return deferChildren(edge, ancestors);
  }

  attach(edge, additions) {
    return this.#publish(edge, {additions});
  }

  refineEdge(edge, additions) {
    return this.#publish(edge, {refining: true, additions});
  }

  #publish(candidate, {refining = false, restoring = false, additions = new Map()}) {
    const edge = this.guardEdge(candidate);
    const {parentStateKey: key, row, col} = edge;
    const cells = this.edges.get(key) ?? new Map();
    const id = row + ',' + col;
    const previous = cells.get(id);
    if (refining) {
      if (!previous) throw new Error('Missing partition to refine');
      previous.verifyRefinement(edge);
    } else if (previous) throw new Error('Duplicate cell partition');
    const staged = new Map();
    for (const child of edge.childKeys) {
      if (this.states.has(child)) continue;
      const game = additions.get(child);
      if (game?.key !== child) throw new Error('Missing checkpoint child');
      staged.set(child, game);
    }
    if (!restoring) {
      // Recompute on private copies first. A contradiction may surface
      // several levels above the proposed edge through a shared child.
      const states = new Map([...this.states, ...staged]);
      const edges = new Map(this.edges);
      edges.set(key, new Map(cells).set(id, edge));
      const updates = new Map();
      const writable = game => {
        const copy = Object.create(game);
        copy.L = game.L.map(row => [...row]);
        copy.U = game.U.map(row => [...row]);
        updates.set(game, copy);
        states.set(game.key, copy);
        return copy;
      };
      this.#propagate(new Set([key, ...staged.keys()]), states, edges, writable);
      for (const [game, copy] of updates) Object.assign(game, copy);
    }
    // Publish only after every check. Refinement retains every previous
    // dependency, so the reverse index only ever needs insertions.
    for (const [child, game] of staged) this.states.set(child, game);
    this.edges.set(key, cells);
    cells.set(id, edge);
    for (const child of edge.childKeys) {
      if (!this.#parents.has(child)) this.#parents.set(child, new Set());
      this.#parents.get(child).add(key);
    }
    return edge;
  }

  // Shared children may have several incoming residuals. No threshold is
  // attached to a state or used to derive its certificate.
  recompute(dirty = new Set(this.states.keys())) {
    this.#propagate(dirty, this.states, this.edges, game => game);
  }

  #propagate(dirty, states, edges, writable, witnesses) {
    // A direct update can affect only this state and its incoming paths.
    const affected = new Set(dirty);
    for (const key of affected) for (const parent of this.#parents.get(key) ?? []) affected.add(parent);
    const done = new Set(), active = new Set(), updated = new Set();
    const visit = key => {
      if (!affected.has(key) || done.has(key)) return;
      if (active.has(key)) throw new Error('Cyclic checkpoint dependency');
      active.add(key);
      let game;
      let changed = dirty.has(key);
      for (const edge of edges.get(key)?.values() ?? []) {
        for (const child of edge.childKeys) visit(child);
        if (dirty.has(key) || edge.childKeys.some(child => updated.has(child))) {
          game ??= writable(states.get(key));
          changed = game.derive(edge, edge.bounds(states)) || changed;
        }
      }
      if (changed) {
        game ??= writable(states.get(key));
        const saved = witnesses?.get(key);
        if (saved) game.verify(saved, true);
        game.solveFull();
        updated.add(key);
      }
      active.delete(key);
      done.add(key);
    };
    visit(this.root.key);
    for (const key of dirty) if (!done.has(key)) visit(key);
  }
}

function stateRecord(g) {
  const {key, actions1, actions2, directL: L, directU: U, x, y, canonicalHash} = g;
  return {key, canonicalHash, state: g.stateBuf.toString('base64'), actions1, actions2, L, U, x, y};
}

export class CheckpointStore {
  #saved = new Set();
  #generation;
  #edges = new WeakMap();
  #cold = new WeakMap();

  // Leaf matrices have no derived intersections. Keep the verified endpoints
  // resident for chance backup and fault the matrices back in only on use.
  #pageOut(game, id) {
    if (this.#cold.has(game)) return;
    this.#cold.set(game, id);
    const fields = ['directL', 'directU', 'L', 'U'];
    const restore = () => {
      const {L, U} = JSON.parse(this.readRecord(id));
      const values = [L, U, L.map(row => [...row]), U.map(row => [...row])];
      fields.forEach((field, i) => Object.defineProperty(game, field, {
        configurable: true, enumerable: true, writable: true, value: values[i],
      }));
      this.#cold.delete(game);
    };
    for (const field of fields) Object.defineProperty(game, field, {
      configurable: true, enumerable: true,
      get() { restore(); return game[field]; },
      set(value) { restore(); game[field] = value; },
    });
  }

  #stamp() {
    return statSync(this.manifest, {bigint: true, throwIfNoEntry: false})?.ctimeNs;
  }

  #publish(path, bytes) {
    const tmp = join(this.directory, randomUUID() + '.tmp');
    writeFileSync(tmp, bytes, {flag: 'wx', flush: true});
    renameSync(tmp, path);
  }

  // Full canonical previews are much larger than the live projection.
  // Spill them separately. The manifest commits their content addresses.
  savePlan(key, plan) {
    mkdirSync(this.directory, {recursive: true});
    const bytes = deflateRawSync(serialize({key, plan}), {level: 1});
    const digest = sha256(bytes);
    this.#publish(join(this.directory, digest + '.plan'), bytes);
    return digest;
  }

  loadPlan(key, digest) {
    if (!/^[a-f\d]{64}$/.test(digest)) throw new Error('Invalid plan digest');
    const bytes = readFileSync(join(this.directory, digest + '.plan'));
    if (sha256(bytes) !== digest) throw new Error('Plan digest mismatch');
    const saved = deserialize(inflateRawSync(bytes));
    if (saved.key !== key) throw new Error('Mismatched checkpoint plan');
    return saved.plan;
  }

  constructor(directory, pageAfter = 256) {
    this.pageAfter = pageAfter;
    this.directory = directory;
    this.manifest = join(directory, 'manifest.json');
  }

  exists() { return existsSync(this.manifest); }

  readRecord(id) {
    if (!/^[a-f\d]{64}$/.test(id)) throw new Error('Invalid checkpoint digest');
    const bytes = readFileSync(join(this.directory, id + '.json'));
    if (sha256(bytes) !== id) throw new Error('Checkpoint digest mismatch');
    return bytes;
  }

  save(graph) {
    mkdirSync(this.directory, {recursive: true});
    // Only trust records verified in the current published generation.
    // Rewinding/replacing the manifest makes any other files untrusted orphans.
    if (this.#generation !== this.#stamp()) this.#saved.clear();
    const record = value => {
      const cached = this.#edges.get(value);
      if (cached && this.#saved.has(cached)) return cached;
      const bytes = JSON.stringify(value);
      const id = sha256(bytes);
      if (!this.#saved.has(id)) {
        const path = join(this.directory, id + '.json');
        if (existsSync(path)) this.readRecord(id);
        else this.#publish(path, bytes);
      }
      if (value instanceof ChanceLedger) this.#edges.set(value, id);
      return id;
    };
    for (const [key, plan] of graph.plans) {
      if (!graph.planDigests.has(key)) graph.planDigests.set(key, this.savePlan(key, plan));
    }
    const states = Array.from(graph.states.values(), game => {
      const cold = this.#cold.get(game);
      if (cold && this.#saved.has(cold)) return cold;
      const id = record(stateRecord(game));
      if (graph.states.size > this.pageAfter && game !== graph.root && !graph.edges.has(game.key)) {
        this.#pageOut(game, id);
      }
      return id;
    });
    const edges = Array.from(graph.edges.values()).flatMap(cells => Array.from(cells.values(), record));
    this.#publish(this.manifest, JSON.stringify({version, compat: engineCompatibility(),
      fingerprint: graph.root.fingerprint, states, edges, plans: [...graph.planDigests], widths: [...graph.widths],
      root: graph.root.key, attempts: [...graph.attempts]}));
    this.#saved = new Set([...states, ...edges]);
    this.#generation = this.#stamp();
  }

  load(battleOrPrepared) {
    const p = prepare(battleOrPrepared);
    const manifest = read(this.manifest);
    if (manifest.version !== version || manifest.compat !== p.compat || manifest.fingerprint !== p.fingerprint) {
      throw new Error('Checkpoint version, engine compatibility or fingerprint mismatch');
    }
    const record = id => JSON.parse(this.readRecord(id));
    const edges = manifest.edges.map(id => {
      const edge = new ChanceLedger(record(id));
      this.#edges.set(edge, id);
      return edge;
    });
    const parents = new Set(edges.map(edge => edge.parentStateKey));
    const states = new Map(), witnesses = new Map();
    for (let offset = 0; offset < manifest.states.length; offset += 512) {
      const ids = manifest.states.slice(offset, offset + 512);
      const records = ids.map(record);
      const buffers = records.map(r => Buffer.from(r.state, 'base64'));
      const identities = canonicalizeBatch(p.ctxBuf, buffers);
      records.forEach((r, i) => {
        const game = createState(p, buffers[i], identities[i]);
        if (states.has(game.key) || game.canonicalHash !== r.canonicalHash) throw new Error('Invalid checkpoint identity');
        const {x, y, ...direct} = r;
        game.merge(direct);
        if (parents.has(game.key)) witnesses.set(game.key, {x, y});
        else {
          game.verify({x, y}, true);
          game.solveFull();
          if (manifest.states.length > this.pageAfter && game.key !== manifest.root &&
              sha256(JSON.stringify(stateRecord(game))) === ids[i]) this.#pageOut(game, ids[i]);
        }
        states.set(game.key, game);
      });
    }
    const root = states.get(manifest.root);
    if (root?.fingerprint !== p.fingerprint) throw new Error('Checkpoint root mismatch');
    const graph = LedgerGraph.restore(root, states, edges, witnesses);
    graph.attempts = new Map(manifest.attempts);
    graph.planDigests = new Map(manifest.plans);
    graph.widths = new Map(manifest.widths);
    graph.store = this;
    this.#saved = new Set([...manifest.states, ...manifest.edges]);
    this.#generation = this.#stamp();
    return graph;
  }
}
