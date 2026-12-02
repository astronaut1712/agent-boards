#!/usr/bin/env node
// Makes the npm packages of a release from its files: a package per platform with the binary
// (agent-boards-darwin-arm64 and its siblings), and agent-boards, which has them as optional
// dependencies, so that npm installs only the one for the machine, and runs it.
//
//   node packaging/npm/build.mjs --version 0.6.0 --dist DIR --out DIR [--repository OWNER/REPO]
//
// --dist holds the release's agent-boards-<target>.tar.gz files and its SHA256SUMS. The
// packages go in --out, and the order to publish them in, the platforms first, in --out/ORDER.

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

const PLATFORMS = [
  { target: "aarch64-apple-darwin", os: "darwin", cpu: "arm64", what: "macOS on Apple silicon" },
  { target: "x86_64-apple-darwin", os: "darwin", cpu: "x64", what: "macOS on Intel" },
  // Static, with musl: it runs on any Linux, glibc or not.
  { target: "aarch64-unknown-linux-musl", os: "linux", cpu: "arm64", what: "Linux on arm64" },
  { target: "x86_64-unknown-linux-musl", os: "linux", cpu: "x64", what: "Linux on x86_64" },
];

function fail(message) {
  console.error(`build.mjs: ${message}`);
  process.exit(1);
}

function options() {
  const args = process.argv.slice(2);
  const opts = { repository: process.env.GITHUB_REPOSITORY || "astronaut1712/agent-boards" };
  for (let i = 0; i < args.length; i += 2) {
    const name = args[i].replace(/^--/, "");
    if (!["version", "dist", "out", "repository"].includes(name) || args[i + 1] === undefined) {
      fail(`unknown or incomplete option ${args[i]}`);
    }
    opts[name] = args[i + 1];
  }
  for (const name of ["version", "dist", "out"]) {
    if (!opts[name]) fail(`--${name} is needed`);
  }
  if (!/^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(opts.version)) {
    fail(`${opts.version} isn't a version like 0.6.0`);
  }
  if (!/^[\w.-]+\/[\w.-]+$/.test(opts.repository)) {
    fail(`${opts.repository} isn't a repository like owner/name`);
  }
  return opts;
}

/** The checksums in a SHA256SUMS file, by file name. */
function checksums(file) {
  const sums = new Map();
  for (const line of fs.readFileSync(file, "utf8").split("\n")) {
    const m = /^([0-9a-f]{64}) [ *](.+)$/.exec(line.trim());
    if (m) sums.set(m[2], m[1]);
  }
  return sums;
}

function sha256(file) {
  return createHash("sha256").update(fs.readFileSync(file)).digest("hex");
}

function writeJson(file, value) {
  fs.writeFileSync(file, `${JSON.stringify(value, null, 2)}\n`);
}

const opts = options();
const version = opts.version;
const description = /^description = "(.*)"$/m.exec(
  fs.readFileSync(path.join(ROOT, "Cargo.toml"), "utf8"),
)?.[1];
if (!description) fail("Cargo.toml has no description");
const repo = `https://github.com/${opts.repository}`;
// Trusted publishing from GitHub Actions needs it to name the repository exactly so.
const repository = { type: "git", url: `git+${repo}.git` };
const common = {
  version,
  license: "MIT",
  homepage: `${repo}#readme`,
  bugs: `${repo}/issues`,
  repository,
};

const sums = checksums(path.join(opts.dist, "SHA256SUMS"));
fs.rmSync(opts.out, { recursive: true, force: true });
fs.mkdirSync(opts.out, { recursive: true });
const scratch = fs.mkdtempSync(path.join(os.tmpdir(), "agent-boards-npm-"));
const order = [];
try {
  for (const p of PLATFORMS) {
    const file = `agent-boards-${p.target}.tar.gz`;
    const tarball = path.join(opts.dist, file);
    if (!fs.existsSync(tarball)) fail(`${tarball} is missing`);
    if (sums.get(file) !== sha256(tarball)) fail(`${file} doesn't match its SHA256SUMS line`);
    execFileSync("tar", ["-xzf", tarball, "-C", scratch]);
    const from = path.join(scratch, `agent-boards-${p.target}`);

    const name = `agent-boards-${p.os}-${p.cpu}`;
    const dir = path.join(opts.out, name);
    fs.mkdirSync(path.join(dir, "bin"), { recursive: true });
    const bin = path.join(dir, "bin", "agent-boards");
    fs.copyFileSync(path.join(from, "agent-boards"), bin);
    fs.chmodSync(bin, 0o755);
    fs.copyFileSync(path.join(from, "LICENSE"), path.join(dir, "LICENSE"));
    fs.writeFileSync(
      path.join(dir, "README.md"),
      `# ${name}\n\nThe agent-boards binary for ${p.what}. Install [agent-boards](${repo}) ` +
        "itself, which installs this package on the machines it is for:\n\n" +
        "```sh\nnpm install -g agent-boards\n```\n",
    );
    writeJson(path.join(dir, "package.json"), {
      name,
      ...common,
      description: `The agent-boards binary for ${p.what}`,
      os: [p.os],
      cpu: [p.cpu],
      files: ["bin/agent-boards", "README.md", "LICENSE"],
      preferUnplugged: true,
    });
    // The one this machine can run has to be the version it is packaged as.
    if (p.os === process.platform && p.cpu === process.arch) {
      const said = execFileSync(bin, ["--version"], { encoding: "utf8" }).trim();
      if (said !== `agent-boards ${version}`) fail(`${name}'s binary says ${said}`);
    }
    order.push(name);
  }

  const dir = path.join(opts.out, "agent-boards");
  fs.mkdirSync(path.join(dir, "bin"), { recursive: true });
  const shim = path.join(dir, "bin", "agent-boards.js");
  fs.copyFileSync(path.join(ROOT, "packaging", "npm", "agent-boards.js"), shim);
  fs.chmodSync(shim, 0o755);
  fs.copyFileSync(path.join(ROOT, "README.md"), path.join(dir, "README.md"));
  fs.copyFileSync(path.join(ROOT, "LICENSE"), path.join(dir, "LICENSE"));
  writeJson(path.join(dir, "package.json"), {
    name: "agent-boards",
    ...common,
    description,
    keywords: ["ai", "agents", "claude-code", "codex", "kiro", "gemini", "dashboard", "tui", "cli"],
    bin: { "agent-boards": "bin/agent-boards.js" },
    files: ["bin/agent-boards.js", "README.md", "LICENSE"],
    engines: { node: ">=18" },
    optionalDependencies: Object.fromEntries(order.map((name) => [name, version])),
  });
  order.push("agent-boards");
} finally {
  fs.rmSync(scratch, { recursive: true, force: true });
}
fs.writeFileSync(path.join(opts.out, "ORDER"), `${order.join("\n")}\n`);
console.log(`agent-boards ${version}: ${order.join(", ")} in ${opts.out}`);
