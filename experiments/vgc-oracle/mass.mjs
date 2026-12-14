// Every binary64 probability is an integer multiple of 2^-1074. Compare
// products at a common depth so neither addition nor underflow breaks ties.
const bits = new DataView(new ArrayBuffer(8));
const hidden = 1n << 52n;

export function units(p) {
  bits.setFloat64(0, p);
  const raw = bits.getBigUint64(0);
  const exponent = raw >> 52n;
  const fraction = raw & (hidden - 1n);
  return exponent ? (hidden + fraction) << (exponent - 1n) : fraction;
}

export const minNormal = 2 ** -1022;

export function visitMasses(partition, visit) {
  function depth(part) {
    let n = 1;
    for (const o of part.outcomes) {
      if (Object.hasOwn(o, 'forced')) n = Math.max(n, 1 + depth(o.forced));
    }
    return n;
  }
  const scale = 1074 * depth(partition);
  function walk(part, mass) {
    const factor = mass >> 1074n;
    if (part.remainingMass) visit(null, factor * units(part.remainingMass));
    for (const o of part.outcomes) {
      const p = factor * units(o.probability);
      if (o.probability >= minNormal && Object.hasOwn(o, 'forced')) walk(o.forced, p);
      else visit(o, p);
    }
  }
  walk(partition, 1n << BigInt(scale));
  // Round nonnegative totals up, including products below Number.MIN_VALUE.
  return mass => {
    const shift = Math.max(scale - 1074, mass.toString(2).length - 53);
    const whole = mass >> BigInt(shift);
    return Number(whole + BigInt((whole << BigInt(shift)) < mass)) * 2 ** (shift - scale);
  };
}
