import {existsSync, mkdirSync, readFileSync, renameSync, writeFileSync} from 'node:fs';
import {randomUUID} from 'node:crypto';
import {join} from 'node:path';
import {ChanceLedger} from './chance-ledger.mjs';
import {canonicalizeBatch, createState, prepare, sha256} from './native-state.mjs';

const version = 1;
const read = path => JSON.parse(readFileSync(path, 'utf8'));

export function importW10(w10Path, battleOrPrepared) {
  const prepared = prepare(battleOrPrepared);
  const data = read(w10Path);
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
function withoutBackEdges(edge, ancestors) {
  let changed = false;
  const rewrite = ({remainingMass, outcomes}) => ({
    remainingMass,
    outcomes: outcomes.map(o => {
      if (Object.hasOwn(o, 'forced')) return {probability: o.probability, forced: rewrite(o.forced)};
      if (Object.hasOwn(o, 'childKey') && ancestors.has(o.childKey)) {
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
  }

  attach(edge) {
    const {parentStateKey: key, row, col} = edge;
    const parent = this.states.get(key);
    if (!parent?.rows.includes(row) || !parent.cols.includes(col)) throw new Error('Invalid partition parent');
    // Include every incoming path to a shared state, even after a resume.
    const ancestors = new Set([key]);
    for (const ancestor of ancestors) {
      for (const parentKey of this.#parents.get(ancestor) ?? []) ancestors.add(parentKey);
    }
    edge = withoutBackEdges(edge, ancestors);
    for (const child of edge.childKeys) {
      if (!this.states.has(child)) throw new Error('Missing checkpoint child');
    }
    if (!this.edges.has(key)) this.edges.set(key, new Map());
    const cells = this.edges.get(key);
    const id = row + ',' + col;
    if (cells.has(id)) throw new Error('Duplicate cell partition');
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
    const done = new Set(), active = new Set(), updated = new Set();
    const visit = key => {
      if (done.has(key)) return;
      if (active.has(key)) throw new Error('Cyclic checkpoint dependency');
      active.add(key);
      const game = this.states.get(key);
      let changed = dirty.has(key);
      for (const edge of this.edges.get(key)?.values() ?? []) {
        for (const child of edge.childKeys) visit(child);
        if (dirty.has(key) || edge.childKeys.some(child => updated.has(child))) {
          changed = game.derive(edge, edge.bounds(this.states)) || changed;
        }
      }
      if (changed) {
        game.solveFull();
        updated.add(key);
      }
      active.delete(key);
      done.add(key);
    };
    visit(this.root.key);
  }
}

function stateRecord(g) {
  const {key, actions1, actions2, directL: L, directU: U, x, y, canonicalHash} = g;
  return {key, canonicalHash, state: g.stateBuf.toString('base64'), actions1, actions2, L, U, x, y};
}

export class CheckpointStore {
  constructor(directory) {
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
    const publish = (path, bytes) => {
      const tmp = join(this.directory, randomUUID() + '.tmp');
      writeFileSync(tmp, bytes, {flag: 'wx', flush: true});
      renameSync(tmp, path);
    };
    const record = value => {
      const bytes = JSON.stringify(value);
      const id = sha256(bytes);
      const path = join(this.directory, id + '.json');
      if (existsSync(path)) this.readRecord(id);
      else publish(path, bytes);
      return id;
    };
    const states = Array.from(graph.states.values(), g => record(stateRecord(g)));
    const edges = Array.from(graph.edges.values()).flatMap(cells => Array.from(cells.values(), record));
    publish(this.manifest, JSON.stringify({version, fingerprint: graph.root.fingerprint, states, edges,
      root: graph.root.key, attempts: [...graph.attempts]}));
  }

  load(battleOrPrepared) {
    const p = prepare(battleOrPrepared);
    const manifest = read(this.manifest);
    if (manifest.version !== version || manifest.fingerprint !== p.fingerprint) {
      throw new Error('Checkpoint version or fingerprint mismatch');
    }
    const record = id => JSON.parse(this.readRecord(id));
    const records = manifest.states.map(record);
    const buffers = records.map(r => Buffer.from(r.state, 'base64'));
    const identities = canonicalizeBatch(p.ctxBuf, buffers);
    const states = new Map();
    records.forEach((r, i) => {
      const game = createState(p, buffers[i], identities[i]);
      if (states.has(game.key) || game.canonicalHash !== r.canonicalHash) throw new Error('Invalid checkpoint identity');
      game.merge(r, true);
      states.set(game.key, game);
    });
    const root = states.get(manifest.root);
    if (root?.fingerprint !== p.fingerprint) throw new Error('Checkpoint root mismatch');
    const graph = new LedgerGraph(root);
    graph.states = states;
    graph.attempts = new Map(manifest.attempts);
    for (const id of manifest.edges) graph.attach(new ChanceLedger(record(id)));
    graph.recompute();
    return graph;
  }
}
