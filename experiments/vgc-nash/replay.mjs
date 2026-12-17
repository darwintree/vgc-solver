// Offline arithmetic only. The caller must authenticate the event distribution,
// proofs, precommitted slot/offset and the complete independent draw stream.
const S = 1n << 63n;

// Check a proposed 2 x 2 support against both entire action axes. The
// numerator is in ticks times denominator. No floating-point LP tolerance.
export function checkSupport(dump, side, [i, k], [j, l]) {
  const [header, rows, cols, ...lines] = dump.trim().split(/\r?\n/);
  const meta = Object.fromEntries(header.split(' ').map(word => word.split('=')));
  const m = Number(meta.rows), n = Number(meta.cols);
  const valid = (index, count) => Number.isSafeInteger(index) && index >= 0 && index < count;
  if (BigInt(meta.scale) !== S || ![0, 1].includes(side)
      || !rows.startsWith('rows=') || JSON.parse(rows.slice(5)).length !== m
      || !cols.startsWith('cols=') || JSON.parse(cols.slice(5)).length !== n
      || !valid(i, m) || !valid(k, m) || !valid(j, n) || !valid(l, n))
    throw Error('invalid matrix or support');
  const a = Array.from({length: m}, () => []);
  for (const line of lines) {
    const [tag, row, col, low, high] = line.split(' ');
    const r = Number(row), c = Number(col), lo = BigInt(low), hi = BigInt(high);
    if (tag !== 'cell' || !valid(r, m) || !valid(c, n) || a[r][c] !== undefined
        || lo < 0n || lo > hi || hi > S) throw Error('invalid cell');
    a[r][c] = side ? hi : lo;
  }
  const v = (r, c) => a[r][c] ?? (side ? S : 0n);
  const delta = v(i, j) + v(k, l) - v(i, l) - v(k, j);
  const sign = delta < 0n ? -1n : 1n;
  const denominator = sign * delta;
  const split = d => [d * sign, denominator - d * sign];
  const x = split(v(k, l) - v(k, j)), y = split(v(k, l) - v(i, l));
  if ([...x, ...y].some(w => w <= 0n)) throw Error('no interior solution on support');
  const pay = c => v(i, c) * x[0] + v(k, c) * x[1];
  const cost = r => v(r, j) * y[0] + v(r, l) * y[1];
  const numerator = pay(j);
  const tightRows = [], tightCols = [];
  for (let r = 0; r < m; ++r) {
    if (cost(r) > numerator) throw Error('profitable row ' + r);
    if (cost(r) === numerator) tightRows.push(r);
  }
  for (let c = 0; c < n; ++c) {
    if (pay(c) < numerator) throw Error('profitable column ' + c);
    if (pay(c) === numerator) tightCols.push(c);
  }
  return {x, y, numerator, denominator, tightRows, tightCols};
}

export function replayGain(dump, {side, slot, offset, draws}) {
  const [header, ...lines] = dump.trim().split(/\r?\n/);
  if (!header.split(' ').includes('scale=' + S)) throw Error('invalid scale');
  if (side !== 0 && side !== 1) throw Error('invalid side');
  if (typeof slot !== 'bigint' || slot < 1n || typeof offset !== 'bigint' || offset < 0n)
    throw Error('invalid allocation');
  if (!Array.isArray(draws) || !draws.length) throw Error('missing draws');

  let end = 0n, direct = 0n;
  const events = lines.map((line, index) => {
    const fields = line.split(' ');
    if (fields.length !== 9 || fields[0] !== 'event' || fields[1] !== String(index)
        || fields.slice(2).some(field => !/^\d+$/.test(field))) throw Error('invalid event');
    const [mass, , , , lo, hi] = fields.slice(2).map(BigInt);
    end += mass;
    if (end > S || lo > hi || hi > S) throw Error('invalid mass or interval');
    const value = side === 0 ? lo : S - hi;
    direct += mass * value;
    return {end, value};
  });

  let product = 1n;
  const visited = new Set();
  let covered = 0;
  for (const ticket of draws) {
    if (typeof ticket !== 'bigint' || ticket < 0n || ticket >= S) throw Error('invalid ticket');
    const event = events.find(e => ticket < e.end);
    if (event) {
      visited.add(event);
      ++covered;
    }
    product *= offset + (event?.value ?? 0n);
  }
  // Invert the product test on the integer grid. Missing mass earns zero.
  const limit = product / (1000000n * slot * (slot + 1n));
  let gain = 0n, high = S + 1n;
  while (high - gain > 1n) {
    const mid = (gain + high) >> 1n;
    if ((offset + mid) ** BigInt(draws.length) <= limit) gain = mid;
    else high = mid;
  }
  return {gain, covered, distinct: visited.size, direct: direct / S, mass: end};
}
