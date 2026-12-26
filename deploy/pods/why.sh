#!/usr/bin/env bash
# Runs a command for GitHub. If it fails, the reason is also shown on the run's page, without opening the log.
#   deploy/pods/why.sh PIECES COMMAND…
# PIECES: how many messages the reason may take, each at most 1450 characters.
set -uo pipefail
pieces="$1"; shift
log="$(mktemp)"
trap 'rm -f "$log"' EXIT
"$@" 2>&1 | tee "$log"
code="${PIPESTATUS[0]}"
[ "$code" = 0 ] && exit 0
node -e '
  const { readFileSync } = require("fs"), [file, pieces] = process.argv.slice(1);
  const lines = readFileSync(file, "utf8").replace(/\x1b\[[0-9;]*m/g, "").split(/\r?\n/)
    .map(line => line.replace(/\bcrates\/([a-z-]+)\/src\//g, "$1/").slice(0, 500)).filter(line => line.trim());
  // First the parts that failed (test.sh), then the lines that name an error, some with what follows them, and
  // then the end of the log. Postgres calls it an error when somebody hangs up; that is no reason.
  const chosen = new Set();
  const choose = (pattern, after = 0) => lines.forEach((line, n) => { if (pattern.test(line)) for (let i = n; i <= n + after; i++) if (lines[i]) chosen.add(lines[i]); });
  choose(/^NO  /);
  choose(/^ +NO  /, 2);
  choose(/^(?!.* LOG:).*\berror(\[E\d+\])?:/);
  choose(/panicked at/, 3);
  choose(/^test .*FAILED|"level":"(ERROR|WARN)"/);
  for (const line of lines.slice(-30)) chosen.add(line);
  const messages = [""];
  for (const line of chosen) {
    if ((messages.at(-1) + line).length > 1440) messages.push("");
    messages[messages.length - 1] += line + "\n";
  }
  for (const message of messages.slice(0, Number(pieces))) {
    console.log("::error::" + message.trim().replaceAll("%", "%25").replaceAll("\r", "%0D").replaceAll("\n", "%0A"));
  }
' "$log" "$pieces"
exit "$code"
