import { test } from "node:test";
import { assertEquals } from "@std/assert";
import { ChildProcess, MAX_LINE_BYTES, TAIL_LINES } from "./process.ts";

test("output comes line by line, and only the tail is kept", async () => {
  const seen: string[] = [];
  const child = new ChildProcess("sh", "sh", {
    args: ["-c", `for i in $(seq 1 ${TAIL_LINES + 50}); do echo $i; done`],
    onLine: (_, line) => seen.push(line),
  });
  const { code, output } = await child.exited;
  assertEquals(code, 0);
  assertEquals(seen.length, TAIL_LINES + 50);
  const tail = output.split("\n");
  assertEquals(tail.length, TAIL_LINES);
  assertEquals(tail.at(-1), `${TAIL_LINES + 50}`);
});

test("a long line is cut", async () => {
  const child = new ChildProcess("sh", "sh", {
    args: ["-c", `head -c ${MAX_LINE_BYTES * 2} /dev/zero | tr '\\0' x`],
  });
  const { output } = await child.exited;
  assertEquals(output.length, MAX_LINE_BYTES + 1);
});

test("a process that ignores SIGTERM is killed", async () => {
  // It says "ready" once the trap is set.
  const { promise: ready, resolve } = Promise.withResolvers<void>();
  const child = new ChildProcess("stubborn", "sh", {
    args: ["-c", "trap '' TERM; echo ready; sleep 30"],
    onLine: (_, line) => {
      if (line === "ready") resolve();
    },
  });
  await ready;
  // Killed, not ended by its own sleep: 128 + SIGKILL.
  const { code } = await child.stop(200);
  assertEquals(code, 137);
});

test("a process that waits after SIGTERM is stopped by a second", async () => {
  // As a node draining packets in flight: the first SIGTERM only starts
  // its wait, the second ends it, cleanly. The shell runs a trap only once
  // the command in front of it ends, and two SIGTERMs still pending merge
  // into one, which would leave it counting one and killed. So it waits
  // in `wait`, which a trapped signal interrupts at once, rather than in
  // `sleep`, and `stop` gives each SIGTERM time on a loaded machine.
  const { promise: ready, resolve } = Promise.withResolvers<void>();
  const child = new ChildProcess("draining", "sh", {
    args: [
      "-c",
      "n=0; trap 'n=$((n + 1)); [ $n -ge 2 ] && exit 0' TERM; echo ready; " +
      "while :; do sleep 0.05 & wait $!; done",
    ],
    onLine: (_, line) => {
      if (line === "ready") resolve();
    },
  });
  await ready;
  const { code } = await child.stop(1_000);
  assertEquals(code, 0);
});
