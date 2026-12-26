const SHORTEST = 200;
const FIRST = 2_000;
const LONGEST = 10_000;

/**
 * How long to wait before connecting again, in milliseconds: somewhere between 0.2 and 2 seconds at first, and up to
 * twice as long after every failure. The service restarts one copy at a time, with everyone on it at once: the
 * randomness keeps them from all coming back in the same moment.
 */
export function reconnectPause(failures: number, random: () => number = Math.random): number {
  const longest = Math.min(FIRST * 2 ** Math.min(failures, 10), LONGEST);
  return SHORTEST + random() * (longest - SHORTEST);
}
