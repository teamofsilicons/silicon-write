import test from "node:test";
import assert from "node:assert/strict";
import { reconnectPause } from "../lib/write/reconnect";

test("the first try comes after 0.2 to 2 seconds", () => {
  assert.equal(reconnectPause(0, () => 0), 200);
  assert.equal(reconnectPause(0, () => 1), 2000);
  const pauses = Array.from({ length: 200 }, () => reconnectPause(0));
  assert.ok(pauses.every(pause => pause >= 200 && pause <= 2000));
  assert.ok(new Set(pauses).size > 100, "not everyone comes back at the same time");
});

test("every failure allows a longer pause, up to a limit", () => {
  const longest = [0, 1, 2, 3, 4, 50, 5000].map(failures => reconnectPause(failures, () => 1));
  assert.deepEqual(longest, [2000, 4000, 8000, 10_000, 10_000, 10_000, 10_000]);
  assert.equal(reconnectPause(5000, () => 0), 200);
});
