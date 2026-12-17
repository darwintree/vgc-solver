// Bound actual computation in resource-constrained runs. The test runner
// separately controls the number of files running at once.
const max = Number(process.env.VGC_TEST_MAX_THREADS ?? 8);
if (![2, 4, 8].includes(max)) throw new Error('VGC_TEST_MAX_THREADS must be 2, 4 or 8');
export const testThreads = (requested: number) => Math.min(max, requested);
