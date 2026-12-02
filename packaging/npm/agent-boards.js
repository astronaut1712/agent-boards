#!/usr/bin/env node
// agent-boards from npm: runs the binary for this machine, which npm installed along with this
// package from the one for its platform (agent-boards-darwin-arm64 and its siblings).
"use strict";

const { spawn } = require("node:child_process");
const { constants } = require("node:os");

const PACKAGES = {
  "darwin arm64": "agent-boards-darwin-arm64",
  "darwin x64": "agent-boards-darwin-x64",
  "linux arm64": "agent-boards-linux-arm64",
  "linux x64": "agent-boards-linux-x64",
};

function fail(message) {
  process.stderr.write(`agent-boards: ${message}\n`);
  process.exit(1);
}

const pkg = PACKAGES[`${process.platform} ${process.arch}`];
if (!pkg) {
  fail(
    `there is no build for ${process.platform} on ${process.arch}: agent-boards runs on macOS ` +
      "and Linux, on arm64 or x64",
  );
}
let bin;
try {
  bin = require.resolve(`${pkg}/bin/agent-boards`);
} catch {
  fail(
    `${pkg}, which has the binary for this machine, isn't installed. npm leaves it out when ` +
      "it leaves out optional dependencies (--omit=optional): install agent-boards again " +
      "without that",
  );
}
const args = process.argv.slice(2);

// From Node 22.15 and 23.11 on, this process can become the binary, so no Node process stays
// in between: the terminal, its signals and the process tree agent-boards reads are as if it
// had been started directly.
if (typeof process.execve === "function") {
  try {
    process.execve(bin, [bin, ...args], process.env);
  } catch {
    // Run it as a child instead.
  }
}

const child = spawn(bin, args, { stdio: "inherit" });
// Ctrl-C and Ctrl-\ reach the binary from the terminal; a signal sent to this process alone
// is passed on.
for (const signal of ["SIGINT", "SIGQUIT"]) process.on(signal, () => {});
for (const signal of ["SIGTERM", "SIGHUP"]) process.on(signal, () => child.kill(signal));
child.on("error", (e) => fail(`couldn't run ${bin}: ${e.message}`));
child.on("exit", (code, signal) => {
  if (signal) {
    // End the way the binary did, so whoever started this can tell.
    process.removeAllListeners(signal);
    process.kill(process.pid, signal);
    process.exit(128 + (constants.signals[signal] || 0));
  }
  process.exit(code === null ? 1 : code);
});
