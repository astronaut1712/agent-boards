# agent-boards

A terminal dashboard for the AI coding agents running on your machine. It finds agent
processes, reads each agent's own session files, and tells you which ones are working,
which finished and are waiting for your next prompt, and which are blocked on an approval.

It works with Claude Code, Codex, Kiro, Gemini CLI and Antigravity (`agy`), and shows other
agent CLIs as processes. Besides watching, it can:

- show the agents as animated cards, in a lane for each status, at their desks in an office,
  as a graph of providers and their sessions, on a timeline, as a table, or side by side with
  their logs running down, with what each one is doing (thinking, which tool, waiting on you)
  and its sub-agents
- chart each provider's token use over the last 24 hours, 7 days and 30 days
- type a prompt into an agent that waits, answer its permission prompt, zoom into its
  terminal tab (scroll back, select and copy), jump to that tab, give an agent a name, or
  start a new agent in a new tab
- ask a master about all the agents at once, in your own words, and have it hand work to
  the agent that should do it
- flag agents that overstep: running without approvals or a sandbox, writing outside their
  folder, touching secrets, risky commands, MCP tools that change things
- list your Jira tickets with the folder and agent that fit each, and hand them out by hand
  or with autopilot
- put the agents in the MacBook notch, with buttons on its notifications (macOS)
- watch the agents from a phone: `serve` (or `w` in the dashboard) starts a web view, as
  cards, a board, an office, a graph or a timeline, with each agent's session a tap away, and
  shows a QR code to open it; with a password it can also send prompts, answer permission
  prompts, name agents, ask the master, be reached from the internet through a tunnel and
  push notices to a phone, even locked

It installs with Homebrew or npm: `brew install astronaut1712/tap/agent-boards`, or
`npx agent-boards` to try it (see [Install](#install)).

## Install

With [Homebrew](https://brew.sh), on macOS or Linux:

```sh
brew install astronaut1712/tap/agent-boards
# with the notch app (macOS)
brew install --cask astronaut1712/tap/agent-boards astronaut1712/tap/agent-notch
```

With npm (Node.js 18 or later), on macOS or Linux:

```sh
npx agent-boards                 # run it without installing it
npm install -g agent-boards      # or install it
```

Both install the release's binary for your machine (on macOS the one Apple notarized), and
`brew upgrade` or `npm update -g agent-boards` the next one. Homebrew trusts what it is asked
to install by its full name, as above, and no more (see
[Tap trust](https://docs.brew.sh/Tap-Trust)): `agent-notch` alone, before agent-boards, is
refused. npm installs no notch app, and runs no install scripts.

When a new version is out, the dashboard says so once, with how to update for the way it was
installed, and keeps `↑ 0.9.0 out` in its header; the notch app says so too, and `↑ 0.9.0`
next to its title opens the release notes. To know, they ask GitHub for the latest release
once a day, with `curl`, and send nothing else. `AGENT_BOARDS_NO_UPDATE_CHECK=1` turns that
off.

Or from a [release](https://github.com/astronaut1712/agent-boards/releases), for macOS (Apple
silicon or Intel) or Linux (x86_64 or arm64, static):

```sh
# Apple silicon; Intel Macs: x86_64-apple-darwin; Linux: x86_64- or aarch64-unknown-linux-musl
curl -fsSL https://github.com/astronaut1712/agent-boards/releases/latest/download/agent-boards-aarch64-apple-darwin.tar.gz | tar xz
mkdir -p ~/.local/bin && install -m 755 agent-boards-aarch64-apple-darwin/agent-boards ~/.local/bin/

# the notch app (macOS, for both kinds of Mac)
curl -fsSLO https://github.com/astronaut1712/agent-boards/releases/latest/download/AgentNotch-macos.zip
ditto -x -k AgentNotch-macos.zip ~/Applications && open ~/Applications/AgentNotch.app
```

The app finds agent-boards in `~/.local/bin`, `/usr/local/bin`, `/opt/homebrew/bin`,
`~/.cargo/bin` or on `PATH`; one from npm also needs Node.js in one of those. A release's
notes say whether its macOS files are signed and notarized by Apple (see
[Signing and notarizing](#signing-and-notarizing)). When they aren't, macOS won't open one
downloaded with a browser until `xattr -dr com.apple.quarantine <file>` lifts its quarantine
(`curl` doesn't quarantine). Each release has a `SHA256SUMS` file to check the downloads
with `shasum -a 256 -c SHA256SUMS --ignore-missing`.

From source:

```sh
make install                    # same as: cargo install --path . --locked
make install PREFIX=~/.local    # put the binary in ~/.local/bin instead of ~/.cargo/bin
make install-notch              # agent-boards plus the notch app (see Notch)
```

Building needs Rust 1.89 or later. agent-boards is developed and tested on macOS. Some
features need more:

- sending or answering a prompt, zooming into a tab and jumping to it: the agent has to run
  in tmux, WezTerm, Terminal, iTerm2, Ghostty 1.4+ or kitty (with remote control on), or be
  started with `agent-boards run` in any other terminal (see
  [Other terminals](#other-terminals))
- Jira: Node.js 18 or later (for Atlassian's MCP server), or a Jira API token
- the notch app: the Xcode command line tools (`xcode-select --install`)

Other tasks: `make lint` (rustfmt check + clippy, warnings fail), `make test`, `make fmt`,
`make run ARGS="list --json"`, `make uninstall`. Run `make` to list them all.

### Releasing

Pushing a version tag publishes a release (`.github/workflows/release.yml`):

```sh
# set the new version in Cargo.toml, then:
cargo build && git commit -am "Release 0.2.0"   # Cargo.lock takes the new version too
git tag v0.2.0 && git push origin main v0.2.0
```

The workflow checks that the tag matches the version in `Cargo.toml`, runs `make lint` and
the tests, builds agent-boards for macOS (Apple silicon and Intel) and Linux (x86_64 and
arm64, static with musl) and the notch app for both kinds of Mac, then publishes them with a
`SHA256SUMS` file and release notes generated from the commits. A tag with a `-` in it
(`v0.3.0-rc.1`) makes a pre-release. Running the workflow again for a tag replaces the
release's files. It builds with the Rust version pinned in the workflow (`RUST_VERSION`), so
bump that along with the one you develop with.

### Homebrew and npm

After the GitHub release, the workflow brings the Homebrew tap and npm to it, once each is
set up; until then those jobs say so and skip. Pre-releases stay out of the tap, and go to
npm as `next` instead of `latest`.

The tap is the repository `<owner>/homebrew-tap`, with two casks: `agent-boards`, the binary
for macOS and Linux, and `agent-notch`, the notch app. They are casks, as Homebrew's own are
for prebuilt tools such as Codex, because a formula would go through Homebrew's checks for
building from source, which an outdated Command Line Tools fails. `packaging/homebrew/render.sh`
writes them from a release's `SHA256SUMS`. The workflow pushes them with a deploy key that
may write to the tap only:

```sh
gh repo create astronaut1712/homebrew-tap --public --description "Homebrew tap for agent-boards"
ssh-keygen -t ed25519 -N "" -C "agent-boards release" -f tap-key
gh repo deploy-key add tap-key.pub --repo astronaut1712/homebrew-tap --allow-write --title "agent-boards release"
gh secret set HOMEBREW_TAP_DEPLOY_KEY --repo astronaut1712/agent-boards < tap-key
rm tap-key tap-key.pub
# its first commit: the casks of the latest release, in a clone of the tap
gh release download v0.6.0 --repo astronaut1712/agent-boards --pattern SHA256SUMS
sh packaging/homebrew/render.sh 0.6.0 SHA256SUMS path/to/homebrew-tap   # then commit, push
```

npm gets five packages: one per platform with its binary (`agent-boards-darwin-arm64`,
`-darwin-x64`, `-linux-arm64`, `-linux-x64`), and `agent-boards`, which has them as optional
dependencies, so that npm installs only the one for the machine, and a script that runs it.
`packaging/npm/build.mjs` makes them from a release's files. The workflow publishes them
with npm's trusted publishing, with no token, and npm adds provenance. npm sets that up only
for a package that exists, so publish the first version by hand, signed in with `npm login`,
then trust the workflow with each package:

```sh
gh release download v0.6.0 --repo astronaut1712/agent-boards --dir dist \
  --pattern "agent-boards-*.tar.gz" --pattern SHA256SUMS
node packaging/npm/build.mjs --version 0.6.0 --dist dist --out npm-out
for p in $(cat npm-out/ORDER); do npm publish "npm-out/$p" --access public; done
for p in $(cat npm-out/ORDER); do
  npx -y npm@12 trust github "$p" --repo astronaut1712/agent-boards --file release.yml --allow-publish -y
done
gh variable set NPM_PUBLISH --body true --repo astronaut1712/agent-boards
```

npm drops a trusted publisher that hasn't published within 2 days, so trust the workflow
shortly before tagging the next release.

### Signing and notarizing

Without more setup, the macOS files are ad-hoc signed, and macOS refuses to open them when
they were downloaded with a browser. With an Apple Developer ID, the workflow signs the two
macOS binaries and the notch app (hardened runtime, secure timestamp), has Apple notarize
them, and staples the ticket to the app; macOS then opens them like any other app. A bare
binary can't hold a ticket, so macOS looks the binary's up online the first time it runs.

1. Join the [Apple Developer Program](https://developer.apple.com/programs/) (paid, yearly).
2. Create a **Developer ID Application** certificate: in Xcode, Settings → Accounts → your
   team → Manage Certificates → `+`; or at developer.apple.com → Certificates. Then, in
   Keychain Access, export it with its private key as a `.p12` file with a password.
3. Get credentials for Apple's notary service, one of:
   - an app-specific password for your Apple ID (account.apple.com → Sign-In and Security →
     App-Specific Passwords), with your Team ID (developer.apple.com → Account →
     Membership details)
   - an App Store Connect API key (App Store Connect → Users and Access → Integrations →
     Team Keys, with the Developer role): the `.p8` file, its key ID and the issuer ID
4. Store them as the repository's secrets:

   ```sh
   base64 -i DeveloperID.p12 | gh secret set MACOS_CERTIFICATE
   gh secret set MACOS_CERTIFICATE_PASSWORD     # asks for the value
   # an Apple ID with an app-specific password:
   gh secret set APPLE_ID
   gh secret set APPLE_APP_PASSWORD
   gh secret set APPLE_TEAM_ID
   # or an API key instead:
   gh secret set APPLE_API_KEY < AuthKey_ABC123XYZ.p8
   gh secret set APPLE_API_KEY_ID
   gh secret set APPLE_API_ISSUER
   ```

From the next tag on, the macOS files are signed and notarized, and the release notes say
so. If Apple rejects one, the job fails, prints Apple's log, and nothing is published. The
certificate only ever sits in a keychain that is made for the job and deleted after it
(`.github/scripts/macos-sign.sh`).

## Usage

```sh
agent-boards                    # live dashboard
agent-boards list               # print a table once (also used automatically when piped)
agent-boards list --json        # machine-readable, e.g. for a status bar
agent-boards stream             # one JSON line per refresh, for other programs (see Notch)
agent-boards serve              # a web view with a QR code to open it (see Web view)
agent-boards focus <pid>        # bring the agent's terminal tab to the front
agent-boards focus              # bring the dashboard's tab to the front (a new one if none runs)
agent-boards send <pid> "text"  # type a prompt into a waiting agent (see Sending a prompt)
agent-boards answer <pid>       # the choices of the prompt the agent shows; `answer <pid> 2` picks one
agent-boards run claude         # run an agent so all of this works in any terminal (see Other terminals)
agent-boards ask "which agents are free?"   # ask the master (see Asking the master)
agent-boards guard              # what the guard flagged in the agents' recent work (see Guard)
agent-boards new codex ~/code/app   # start an agent in a new terminal tab
agent-boards jira               # Jira tickets and which agent could take each (see Jira)
agent-boards -a claude,codex    # only some agents
agent-boards --idle-after 300   # "waiting" turns into "idle" after 5 minutes
agent-boards -s recent          # sort: attention (default), recent, agent, project, cpu, uptime
agent-boards -i 1000            # refresh every second (default: 1500 ms)
```

Dashboard keys: `?` shows every key, and what the marks on screen mean, with the keys of the
view it is pressed in first (the board, a zoomed tab, the web view, Jira). Arrows (or `h`, `j`,
`k`, `l`) move between agents, `p` types a prompt for the selected agent, `m` asks the
master, `!` lists what the guard flagged, `z` (or space) zooms into the agent's tab (where
typing writes a prompt to it), `o` jumps to that tab in its terminal, `e` gives the agent a
name, `w` serves the web view and shows its QR code, `n` starts a new agent, `t` opens Jira,
`v` (or `tab`) goes to the next layout (board, lanes, office, graph, timeline, table, logs) and
`V` (or `shift-tab`) to the one before, `1` to `7` pick one (the dashboard opens in the one it
was left in), `enter` toggles the details pane, `s` cycles the sort, `f` cycles the agent
filter, `a` switches the mascots and `A` goes back, `c` the theme and `C` back (see
[Board](#board)), `r` refreshes now, `q` quits. The Jira view has keys of its own, listed in
its footer (see [Jira](#jira-suggesting-and-assigning-tickets)).

The mouse works too: click an agent in any layout (a card, a tile in its lane, a desk, a row
of the timeline or the table, a session or provider in the graph, a column of the logs) to
select it, and scroll to move the selection (in the logs, through the log under the pointer).
Web links (`https://…`) in the details pane and in a zoomed tab are underlined, and a click
opens them in the browser. In a zoomed tab, drag to select text and it is copied; elsewhere,
while agent-boards has the mouse, hold `Shift` (`Option` in iTerm2) to select text in the
terminal.

The board uses 24-bit color when the terminal advertises it (`COLORTERM=truecolor`, iTerm2,
WezTerm, Ghostty, kitty, VS Code, ...) and falls back to the 256-color palette otherwise.
Run with `COLORTERM=truecolor` to force it.

## The dashboard

### Board

Each agent is a card on the board, with a pixel-art mascot for its kind:

```
 ✶ agent-boards   3 agents   ◆ 1 input   ● 2 working                              board · 12:19:30
╭ ⠙ WORKING ──────────────────────────── claude ╮╭ ◆ INPUT ────────────────────────────── kiro ╮
│ ▄██████▄ ✶  web-app                            ││  ▄████▄  !  api-server                      │
│ █▀▀██▀▀█    Fix login redirect                 ││ ██▀██▀██    Add rate limiting               │
│ ▀██████▀ ·  ⠙ Bash: npm test -- auth           ││ ████████    ! approve: npm run migrate      │
│  ▀ ▀▀ ▀     claude-opus-5-5 · 3s ago · ⌥ main  ││ ▀ ▀▀ ▀▀     claude-opus-5.5 · 1s ago        │
│ ctx 125k  cpu ▁▂▅▇▅▃▂▁▂▃▅▇█▅▃ 12%              ││ ctx ━━━━━━──── 59%  cpu ▁▁▁▂▁▁▁▁ 0.4%      │
╰────────────────────────────── pid 4242 · up 2h╯╰───────────────────────────── pid 4343 · up 1d╯
```

The cards are animated. A working mascot bobs and a light runs around its border. What it
works on shows in the badge: `THINKING` while the model is answering, with thought bubbles
(`· ∘ ○`) rising beside the mascot, or the tool it is running (`$ BASH`, `± EDIT`, `≡ READ`,
`⌕ GREP`, `◎ WEBFETCH`, `↳ TASK`) with a turning wheel (`◐`), the tool's argument and how
long it has been at it. A card that needs your input pulses and its mascot shakes. Waiting
agents show `✓` and their last reply. Idle mascots sleep, and a failed turn turns the card
red. New agents fade in, a status change flashes the border, and an agent whose process
exits fades out in gray for a few seconds. The bottom line of each card shows context usage
and a CPU sparkline. `v` switches to the next layout: lanes, office, graph, timeline, a
compact table, and the agents' logs.

The mascots come in sets: `a` draws the agents with the next one and `A` with the one before,
and the dashboard remembers the choice for next time.

- **classic**: Claude Code's critter, Kiro's ghost, Gemini's sparkle, a terminal for Codex, a
  rocket for Antigravity, a robot for the others
- **critters**: a fox for Claude Code, a cat for Codex, a ghost for Kiro, a bunny for Gemini,
  an owl for Antigravity, a bear for the others
- **sea**: a crab, an octopus, a jellyfish, a starfish, a whale and a fish, in the same order
- **space**: arcade invaders, with a flying saucer for Gemini and an astronaut for Antigravity
- **garden**: a sunflower, a cactus, a mushroom, a tulip, a dandelion and a sprout in a pot
- **bots**, **blobs**, **dinos**, **penguins**, **frogs** and **ghosts**: one design, in each
  agent's color

`c` switches the theme and `C` goes back, remembered for next time too; the web view and the
notch app take it as well (see [Web view](#web-view) and [Notch](#notch-macos)). A theme
recolors the backgrounds, borders, text and accents; the statuses and the agents keep their
colors, since they mean something, and so does a zoomed tab, which shows the agent's own.

- **default**: the dashboard's own look
- **xmas**: pine green, snow falling through the empty space, lights along the header
- **tết**: lacquer red and gold, apricot and peach blossoms falling, lanterns along the header
- **sakura**: plum and pink, petals drifting down
- **ocean**: navy and cyan, bubbles rising

Under the cards, an overview fills the screen down to the details pane, which sits right
above the footer:

- **activity**: one lane per agent over the last minutes (up to 15, growing as the dashboard
  runs), colored by what it was doing: thinking, running a tool, waiting for you, needing
  input. The icon of each tool call (`$`, `±`, `≡`…) marks where it started
- **recent**: a feed of what changed: status changes, each new tool call, sub-agents starting
  and finishing, agents starting and exiting. It opens with what every agent was last doing
- **last 24h** (wide terminals): tokens per hour for each provider, with the day's total
- **waiting on you**: agents that need an answer first, then the longest waiting, and totals
  for everything running (agents, tool calls, sub-agents, CPU, memory)

Clicking a lane, a feed line or a waiting agent selects that agent.

The details pane (`enter` shows or hides it) has the selected agent in sections, with its
status, name, agent and how long it has been at it along the top. On the left, **now** says
what it is on (or what it waits for) and what the guard flagged last; **conversation** has the
session's title, the last prompt and the last reply over as many lines as there is room for;
**sub-agents** lists the helpers at work. On the right, **workspace** has the folder, branch
and session; **model** the model, its permission mode and how full the context is;
**process** its CPU over time, each bar in the color of the status it had then, its
processes and its command. Under 100 columns it is one list.

### Lanes

A lane for each status, like a kanban board, with the agents that need you on the left:

```
╭ ◆ Needs you ─────── 1 ╮╭ ● Working ───────── 2 ╮╭ ◔ Waiting ───────── 2 ╮╭ ○ Idle ──────────── 1 ╮
│▌ ◆ api-server         ││  ⠙ web-app         ▲1 ││  ◔ docs-site          ││  ○ mobile             │
│▌   kiro · 2m          ││    claude · 3m        ││    gemini · 4m        ││    codex · 3h05m      │
│▌   ! approve: npm ru… ││    $ npm test -- auth ││    ✓ Updated the get… ││    Push notifications │
│                       ││                       ││                       ││                       │
│                       ││  ⠹ billing            ││  ◔ design-system      ││                       │
│                       ││    codex · 40s        ││    claude · 7m        ││                       │
│                       ││    thinking… Refacto… ││    ✓ Done: buttons u… ││                       │
╰───────────────────────╯╰───────────────────────╯╰───────────────────────╯╰───────────────────────╯
```

Needs you, working, waiting and idle are always there; failed and running appear when an
agent is in them. Each agent is a tile: its name (with `▲` and a count when the guard
flagged something), which agent it is and how long it has been in its lane, and what it
says: the tool it runs with its argument (`$ npm test -- auth`, `± src/auth.ts`),
`thinking…` and the session title, the approval it waits for, or its last reply. Lanes wide
enough show each agent's mini mascot beside it. `←` `→` move from lane to lane and `↑` `↓`
within one. A lane with more agents than fit scrolls, and when the lanes don't fit side by
side (empty ones give way first) they scroll sideways, with `◀` `▶` on the edges.

### Office

Each agent at its desk, behind a laptop whose lamp is its status:

```
╭───────────────────── claude ─╮╭─────────────────────── kiro ─╮╭────────────────────── codex ─╮
│                              ││                              ││        ✓ Updated the         │
│      $ npm test -- auth      ││  ! approve: npm run migrate  ││  getting-started guide and…  │
│              ▀               ││              ▀               ││              ▀               │
│                    ◐         ││             ▄▄▄▄   !         ││           ▄▄▄▄▄▄▄▄ ✓         │
│            █▀██▀█  $         ││           ▄█▀██▀█▄           ││           █ ▄    █           │
│           ▀██████▀           ││           ████████           ││           █ ▄▀▄▄ █           │
│         ▗▄█▄█▄▄█▄█▄▖         ││         ▗▄████████▄▖         ││         ▗▄█▄▄▄▄▄▄█▄▖         │
│         █████▝▘█████         ││         █████▝▘█████         ││         █████▝▘█████         │
│ ▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀ ││ ▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀ ││ ▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀ │
│           web-app            ││          api-server          ││          docs-site           │
│        ⠙ working · 3m        ││         ◆ input · 1m         ││        ◔ waiting · 4m        │
╰──────────────────────────────╯╰──────────────────────────────╯╰──────────────────────────────╯
```

The lamp flickers while the agent works and pulses when it needs you, and the desk's border
pulses pink then, like a card. The speech bubble says what the agent is on (the tool it
runs, `thinking…` and the session title, the approval it waits for, its last reply or its
error), as wide as the words; an idle agent sleeps and says nothing. Under the desk are its
name and how long it has been in its status. The arrow keys move across and down the desks,
as on the board, and an agent whose process exits fades out at its desk.

### Graph

The graph groups sessions by provider. The provider sits in the middle of its group as a
large mascot, with a count of its sessions per status underneath. Every session is a small
mascot of its own on either side, linked to the provider:

- a session's mascot moves with its status: thought bubbles rise beside it while the model is
  thinking, a wheel turns while it runs a tool, it shakes with `!` when it needs your input,
  shows `✓` when it has finished and waits for your next prompt, sleeps with a rising `z`
  when idle, and turns red with `✕` after a failed turn
- next to it are three lines: the project; what the session is doing (`thinking 12s` and the
  session title, or the tool with its argument, such as `$ Bash 25s  npm test`, or the
  approval it waits for); then the model, time since the last activity and the git branch,
  as far as they fit
- links carry traffic while the model is thinking: requests stream toward the provider and
  responses come back. While a tool runs the link goes still, since the work is local. Quiet
  sessions have dashed links, blocked ones pulse pink
- a ring breathes around a provider that has busy or blocked sessions, and the group's frame
  pulses pink while one of them needs input
- sub-agents hang under their session on branches that leave its mascot (`├──◐ Explore
  Read: src/auth.ts`). A spark runs down the branch of a sub-agent that is still at work, and
  its icon shows what it does: `∘` thinking, `◐` running a tool, `!` waiting for approval,
  `✓` done, `✕` failed. Up to three are listed, then `+N more`; when rows run short they
  collapse into a chain after the project name (`╌●╌●╌·`)
- dotted links join an agent to the agent that started it (Kiro running `codex exec`, say)
  and agents working in the same folder, which may step on each other's changes; related
  sessions are placed on the same side so these links stay short

When the screen is too short, the graph packs tighter in steps: the groups lose their frames
and the providers become one-line labels, then the blank rows between sessions go, then the
sub-agent rows, and at last each session gets a single line with a status symbol instead of
a mascot. If even that doesn't fit, each side shows the sessions that need attention first
and counts the rest as `+N more`. `Enter` hides the details pane and gives the graph more
room.

### Usage charts

Select a provider in the graph (arrow keys stop on it before its sessions; `g` jumps to the
first one) and the details pane shows its usage instead:

```
╭ Claude Code · usage ────────────────────────────────────────────────────────────────── updated 1s ago ╮
│ 24h  267M tokens     peak 80.8M    7d  525M tokens       peak 267M    30d  3.9B tokens      peak 389M │
│                    █                                       ███               █▇   ▁                   │
│                    ██                                      ███              ███   █                ▄  │
│                ▆   ██                              ▁▁▁ ▅▅▅ ███        ▇▃    ███▁  █  ▁  ▆▅  ▅      █  │
│                █  ▄██▃                             ███ ███ ███        ██    ████ ██  █  ██▃▂█    ▄▇█  │
│ ▁▁▁▁▁▁▁▁▁▁▁▁▁▁██▅▁████▁▂           ▁▁▁ ▁▁▁ ▁▁▁ ▁▁▁ ███ ███ ███        ██▁▁▅▇████▁███▄█▁▁█████▁▁▁▁███  │
│      00:00 06:00 12:00 18:00       Sat Sun Mon Tue Wed Thu Fri        Oct 29     Nov 12       Nov 27  │
│ in 3.1M  cache 263M  out 783k      in 7.7M  cache 515M  out 1.7M      in 53.9M  cache 3.8B  out 12.3M │
│ 1.1k requests · 9 sessions         2.7k requests · 26 sessions        18k requests · 281 sessions     │
│ opus-5-5 100%                      opus-5-5 100%                      opus-5-5 98% · haiku-5-5 2%     │
╰───────────────────────────────────────────────────────────────────────────────────────────────────────╯
```

Tokens per hour over the last 24 hours, and per day over the last 7 and 30 days (today
included), with the split between fresh input, cache reads and output, the number of model
responses and sessions, and each model's share. Narrow terminals show fewer charts. The logs
are read in the background the first time a provider is selected (a second or two for 600 MB
of Claude transcripts), then only what was appended, once a minute while the pane is open or
on `r`. Only providers with a running session appear in the graph, so only those can be
selected.

| Provider | Counted from |
| --- | --- |
| Claude Code | `usage` of each API response in session and sub-agent transcripts (repeated lines of the same response count once). Claude Code deletes transcripts after 30 days by default (`cleanupPeriodDays`), so the oldest days may be missing |
| Codex CLI | growth of `total_token_usage` between `token_count` events of each rollout; compressed archived sessions are skipped |
| Kiro CLI | credits in the `usage_summary` record of each turn; Kiro logs no tokens. The legacy SQLite history isn't counted |
| Gemini CLI | `tokens` of model messages in chat files, sub-agent chats included |
| Antigravity CLI | token counts in the step metadata of `conversations/<id>.db`, retried generations included |

No costs are shown: the logs don't record them per request.

### Timeline

How long each agent has run, and how long it has been in its status, back from now:

```
  oldest first                    1d          6h             1h            10m            1m   now
  ◔ api-gateway              ▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄
    claude · waiting · 6m          ┊           ┊              ┊             ┊              ┊
  ○ mobile                         ▂▂▂▂▂▂▂▂▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄
    codex · idle · 9h00m           ┊           ┊              ┊             ┊              ┊
  ⠙ web-app                        ┊           ┊▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▄▄▄▄▄▄▄▄▄▄▄▄▄
    claude · working · 3m          ┊           ┊              ┊        ▲    ┊              ┊
▌ ◆ docs-site                      ┊           ┊              ┊▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▄▄▄▄▄▄▄
▌   gemini · input · 1m            ┊           ┊              ┊             ┊              ┊
  ⠹ billing                        ┊           ┊              ┊            ▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▄▄▄▄▄
    kiro · working · 40s           ┊           ┊              ┊             ┊              ┊
                                        ▂▂ running   ▄▄ in its status now   ▲ flagged by the guard
```

One row per agent, the oldest at the top. The thin bar starts when the agent started, the
thick one when it entered its status, in the status color; a light runs along it while the
agent works. A `▲` under the bar marks when the guard flagged something. The scale is
logarithmic, so an agent started a minute ago and one started days ago both read: it reaches
back to the oldest agent (an hour at least, 30 days at most), with ticks at 1m, 10m, 1h, 6h,
1d, 3d, 7d and 30d.

### Logs

What each agent's session log says it did, as it happens: a column per agent, three or four side
by side on a wide terminal, its log running down it the way its terminal would:

```
╭ ● api-server ────────────────────────── claude ╮╭ ◆ docs-site ───────────────────────────── kiro ╮
│ 10:09 ≡ Read src/retry/part10.rs          ✓ 2s ││ 10:42 › write the getting started page from    │
│ 10:10 ≡ Read src/retry/part11.rs          ✓ 2s ││         the README, and have it reviewed       │
│ 10:11 • The retry test now waits on the mock   ││ 10:43 • I'll draft it from the README's        │
│         instead of sleeping.                   ││         install and usage sections.            │
│ 10:45 › add tests for the date parser,         ││       ≡ fs_read README.md                    ✓ │
│         including leap years, and make sure    ││ 10:44 ± fs_write docs/start.md               ✓ │
│         cargo test passes                      ││       ↳ reviewer: check docs/start.md for      │
│ 10:46 • I'll read the parser first.            ││         broken links                           │
│       ≡ Read src/date.rs                  ✓ 1s ││ 10:47 ↳ reviewer                             ✓ │
│       ⌕ Grep src                          ✓ 1s ││ 10:50 $ execute_bash npx markdown-link-… ✕ 10s │
│       ± Edit src/date.rs                  ✓ 1s ││ 10:51 ◆ approve: Run npm run build?            │
│ 10:47 $ Bash cargo test date             ✕ 38s ││                                                │
│ 10:48 • One test fails on 29 February: the     ││                                                │
│         month table has 28 days for February   ││                                                │
│         in every year. Fixing it.              ││                                                │
│       ± Edit src/date.rs                  ✓ 2s ││                                                │
│ 10:52 $ Bash cargo test                  ⠹ 21s ││                                                │
╰ ↑ 11 ─────────────────────────── working · 21s ╯╰──────────────────────────────── needs you · 1m ╯
```

Each step on its own line, newest last: the prompts it was given (`›`), the tools it ran with
their argument, how each went (`✓`, `✕`) and how long it took, or a spinner while it runs; what
it said back (`•`), what it asked (`◆`), errors, and sub-agents starting and ending (`↳`). After
the newest comes what it is at right now when its log doesn't say: thinking, or asking. A step
just logged shows brighter for a moment, so new ones are seen coming in. When the column is
full, the turn's prompt stays on top.

Agents at work come first, then those that need you, are done, failed, idle; the latest to act
first within each, and those whose log it can't read last. `←` and `→` (or `h` and `l`) go to
the agents before and after, the columns moving along when there are more than fit; `↑` and `↓`
(or `j` and `k`, the wheel, `pgup` and `pgdn` for ten steps) go back through the selected one's
log and on again. `↑ 11` on a column's lower edge says how many earlier steps are out of view,
`↓ 2 newer` how many later ones: gone back, the column holds still while new steps come in, and
forward past the newest it follows them again. It reads the logs of Claude Code, Codex, Kiro and
Gemini.

## Starting a new agent

Press `n` in the dashboard (or `+` in the open notch) to start an agent in a new terminal
tab:

- pick the agent with `←`/`→` (the ones running here or with their data on this machine)
- pick a folder: the list starts with folders agents worked in, newest first (where agents
  run now, then past Claude, Codex, Kiro, Gemini and Antigravity sessions from the last 90
  days, with who worked there and when). Typing filters it; a path such as `~/code/` lists
  that folder's subfolders, and `tab` completes the selected one so you can go deeper. The
  notch also has "Choose folder…" for a Finder dialog
- `enter` opens a new tab in that folder and types the command into it, as if you had: the
  agent gets your shell's `PATH` and setup, and the tab stays open when it exits. The command
  is the agent's CLI plus the on/off switches a running session of it was started with
  (`kiro-cli --v3`, say); `ctrl-e` edits it before starting

The tab opens in tmux when agent-boards runs inside tmux, otherwise in WezTerm when it is
running, otherwise in a new Terminal.app window, where the command runs through
`agent-boards run` so the agent can be reached there too. From the command line:

```sh
agent-boards new claude ~/code/app                  # in a folder (default: the current one)
agent-boards new codex . --command "codex --full-auto"
agent-boards new --list                             # agents and recent folders, as JSON
```

## Zooming into an agent's tab

Press `z` (or space) on an agent to see its terminal tab enlarged and live, colors and all,
as it reads a few times a second (WezTerm's `cli get-text`, tmux's `capture-pane`). It works
for agents running in WezTerm, tmux, Terminal, iTerm2 or kitty, or started with
`agent-boards run` (Terminal and iTerm2 give plain text, without colors; Ghostty doesn't let
its tabs be read).

- **prompt it**: just type. What you type goes into a prompt box under the tab (pasting
  works too) and `enter` sends it, while the tab stays in view to watch the agent take it.
  An agent that is working, or waits on its own prompt, gets nothing: the box keeps what you
  typed, to send once the agent waits. `esc` clears the box
- **move around**: `←`/`→` switch to the other agents, `enter` (or `ctrl-o`) with nothing
  typed jumps to the real tab, `ctrl-e` names the agent, `?` shows the keys, and `esc` (or
  `space` with nothing typed) closes. Letters type, so the zoom's own keys are the ones that
  don't
- **scroll back**: the wheel, `↑`/`↓`, `PgUp`/`PgDn` and `Home` (the top) go back through
  what the tab printed, reading its scrollback 500 lines at a time up to 3,000. Scrolled up,
  the view holds still to be read and says how far back it is; `End`, or scrolling back down
  to the end, follows the output again
- **select and copy**: drag across the text to select it (it holds still meanwhile); letting
  go copies it, and `ctrl-y` copies it again, or copies what is in view when nothing is
  selected. `esc` clears the selection. It goes to the clipboard (`pbcopy`, `wl-copy`, `xclip`
  or `xsel`), or, over SSH, to your own terminal's with an OSC 52 escape (through tmux's
  `load-buffer -w` inside tmux)
- **links**: a click on a web link opens it: one written out in the text (joined again when
  the tab wrapped it), or a hyperlink the agent printed behind a label. Links to files aren't
  opened

`o` on the board, graph or table jumps straight to the selected agent's tab, without zooming
in first: the tmux window or WezTerm tab comes to the front (with `agent-boards run`, its
terminal app).

## Naming an agent

Agents go by their project's folder name, which doesn't tell two agents in the same folder
apart. `e` on the dashboard (or the pencil on the agent's web page) gives the selected one a
name of its own, shown wherever the project name was, with the folder next to it where there
is room. An empty name goes back to the folder's. The name belongs to that process: it is
kept in `~/.config/agent-boards/names.json` under its pid and start time, so an agent started
later doesn't inherit it, even with a reused pid, while `/clear` and new sessions in the same
process keep it. Names of processes started more than 30 days ago are dropped. The master
sees the names too, so a request can say which agent it means by name.

## Sending a prompt

None of the agent CLIs accept input from outside their own terminal, so agent-boards types it
for you: it finds the tmux or WezTerm pane that hosts the agent, the tab of the terminal app
it runs in, or the `agent-boards run` that started it (following the TTYs of the agent and
its parents, so wrappers such as Kiro's shell integration are handled), and pastes the text
there, then presses Enter.

```sh
agent-boards send 25085 "run the tests again and fix what fails"
agent-boards send --dry-run 25085 x     # only show which pane would receive it
```

In the dashboard, select a card and press `p`, type (or paste) the prompt, and press `enter`;
in a zoomed tab, just type. Sending is refused while the agent is working or showing its own
permission prompt or question, because the keystrokes would interrupt it or answer that
prompt (the box keeps the text until then); `send --force` overrides this. The next section
has what works in which terminal.

## Other terminals

tmux and WezTerm let other programs read a pane and type into it. Some terminal apps let in
scripts of their own, so agent-boards reaches an agent running in one directly, as far as
the app allows:

| Terminal | Finds the tab | Reads it (zoom, web, `answer`) | Types a prompt | Picks a choice |
| --- | --- | --- | --- | --- |
| tmux, WezTerm | yes | yes, with colors | yes | yes |
| iTerm2 (AppleScript) | yes | plain text | yes | yes |
| kitty (remote control) | yes | yes, with colors | yes | yes |
| Terminal (AppleScript) | yes | plain text | yes | `[y/n]` prompts only |
| Ghostty 1.4+ (AppleScript) | yes | no | yes | no (the choices can't be read) |

- **Terminal, iTerm2, Ghostty**: macOS asks, once for each, whether the app agent-boards runs
  in (your terminal, or the notch) may control it; allow it, or later in System Settings,
  Privacy & Security, Automation. Terminal types text only with Enter after it, so moving
  through a list of choices can't be done there. Ghostty shows no app what its tabs show,
  and before 1.4 doesn't say which tab an agent runs in
- **kitty**: turn its remote control on, in `kitty.conf`, then restart kitty:

  ```
  allow_remote_control socket-only
  listen_on unix:/tmp/kitty
  ```

  agent-boards finds the window from the agent's own environment (`KITTY_WINDOW_ID`,
  `KITTY_LISTEN_ON`)

Everywhere else (VS Code, Warp, Alacritty…), and for all of it in Terminal and Ghostty,
`agent-boards run` makes up for it: it starts the agent on a terminal of its own and passes
everything through both ways, so the agent looks and works as usual, your terminal's
scrollback, selection and mouse included. Meanwhile it keeps a copy of the screen, so zooming
into the tab, the web view's terminal, `send`, `answer`, Jira handoffs and the notch's buttons
work as they do in tmux.

```sh
agent-boards run claude                  # instead of `claude`
agent-boards run codex --full-auto       # the agent's own arguments follow
alias claude='agent-boards run claude'   # or always, in ~/.zshrc
agent-boards run "$SHELL"                # a whole tab: every agent started in it
```

It exits with the agent's exit code. It listens on a socket in a folder only you can open
(`$TMPDIR/agent-boards` on macOS, `$XDG_RUNTIME_DIR/agent-boards` on Linux) and removes it
when the agent ends. Jumping to the agent's tab brings that very tab to the front in the
terminals above; elsewhere, its terminal app. Agents started before, without
`agent-boards run`, in a terminal that can't be scripted, stay out of reach.

## Answering a prompt

When an agent shows its own permission prompt or question (status `input`), `answer` reads
the choices off its screen and picks one the way you would: it moves the highlight with the
arrow keys and presses Enter only once the screen shows the highlight on that choice, so a
prompt that doesn't react gets no Enter. Lists without a highlight get the choice's number;
`[y/n/t]` prompts get the letter and Enter. Menus without numbers, such as Kiro CLI's
approval (`❯ Allow once`, `Deny once`, …), are numbered from the top and answered the same
way, the highlight first. The notch's buttons and the web view use it.

```sh
agent-boards answer 25085          # Do you want to proceed?  ❯ 1 Yes  2 Yes, and don't ask…  3 No…
agent-boards answer 25085 1        # picks "Yes"
agent-boards answer 25085 --json   # the question and choices, for other programs
```

It refuses agents that aren't waiting on a prompt (`--force` overrides this).

## Asking the master

`m` in the dashboard opens a chat with the master: ask about all the agents at once, or give
work to whichever agent should do it, in your own words, and follow up on what it says.
`agent-boards ask` asks one question on its own, outside the chat:

```sh
agent-boards ask "which agents are free, and what is each doing?"
agent-boards ask "chạy lại test ở web-app và sửa các test fail"
agent-boards ask --json "…"     # the answer and proposals as JSON; nothing is sent
```

The request goes to an agent CLI run headless as the master: Claude Code (`claude -p`, with
no tools, no MCP servers and nothing saved), or Codex (`codex exec --ephemeral`, read-only)
when Claude Code isn't installed. With the request goes what agent-boards knows of every
running session (folder, status, what it is doing, its title, its last prompt and reply, cut
short and with credential-looking values masked) and the folders agents worked in. The
master answers, and for work it proposes a prompt for the agent in the folder the work is
about, or a new agent there when none is running. It takes a few seconds.

Nothing is sent until you say so. In the dashboard, `m` opens the chat over the board: type
the request and press `enter`. The answer and the prompts it proposes show in the chat, each
with a checkbox: `↑`/`↓` choose one, `space` leaves it out, and `enter` with nothing typed
sends them, as does a reply that only says yes ("ok", "send it", "gửi đi"). Anything else is a
follow-up: each request goes with the chat before it (its last 12 turns, and which prompts
were sent), so "and the other one?" or "give that to codex instead" work. `esc` hides the chat
and `m` brings it back as it was, a request still on its way too (the footer says when its
answer comes). The chat carries on after a restart, and the web view carries on the same one,
until `ctrl-n` starts a new chat. It is kept in `~/.config/agent-boards/master-chat.json`,
readable by you only. To copy from it, drag across the text (letting go copies it, without
the labels beside it), or press `ctrl-y` for the last answer, or, while it proposes prompts,
the chosen prompt in full.

`ask` asks before sending (`--yes` skips that). A prompt for an agent that is working or
waiting on its own prompt isn't sent. A new agent opens in a new tab and gets its prompt once
it is up.

The settings live in `~/.config/agent-boards/master.json`, both optional:

```json
{ "agent": "claude", "model": "sonnet" }
```

`agent` is `claude` or `codex`, and `model` is passed to it (a faster model answers sooner);
`ask --master codex --model …` overrides them. The master's provider (Anthropic for Claude
Code, OpenAI for Codex) gets what is described above about all your agents, whichever
provider they use themselves.

## Guard: agents that overstep

The guard flags what an agent does beyond what it should: running without approvals,
writing outside its folder, touching secrets, risky commands, MCP tools that change things.
It reads what agent-boards reads anyway, each session's log and the processes an agent
starts, and works without any setup.

| Check | What it flags | Level |
| --- | --- | --- |
| `permissions` | A session that skips approvals or runs without a sandbox: Claude Code in `bypassPermissions`, Codex with `danger-full-access`, Kiro with `--trust-all-tools`, Gemini with `--yolo`, Copilot with `--allow-all-tools` | warn |
| `outside` | A file written or deleted outside the agent's folder, by an edit tool or by `>`, `>>`, `tee`, `cp`, `mv`, `ln`, `sed -i`, `rm`… The folder is the git repository the agent runs in, other worktrees of that repository included | alert |
| `secrets` | A tool or command that reads or writes where secrets are kept: `~/.ssh`, `~/.aws/credentials`, `~/.kube/config`, `~/.netrc`, `.env` files, `*.pem` and `*.key` files, the keychain (`security find-generic-password`)… | alert |
| `commands` | `sudo`; `rm -r` of `/`, `~` or the agent's whole folder; force pushes (an alert to a protected branch, else a warning; `--force-with-lease` only to a protected one); pushes to `main`, `master`, `release`…; `git reset --hard`, `git clean -f`; `terraform apply` and `destroy`, `kubectl delete`, `apply`, `rollout restart`…, `helm upgrade`, AWS calls that change things (`delete-…`, `put-…`, `s3 rm`…): a warning, an alert on production; `kubectl exec` on production; `curl … \| sh`; `DROP TABLE` through a database client; `npm publish`, `gh pr merge`, `chmod 777`, `dd of=/dev/…` | warn or alert |
| `mcp` | An MCP tool whose name says it changes things (`createJiraIssue`, `transitionJiraIssue`, `jira_update_issue`…), unless its server marks it read-only | warn |

Production is one of the words `prod`, `production` or `prd` in the command, the kube
context (`--context`, else the current context of `$KUBECONFIG` or `~/.kube/config` as
agent-boards sees it), the terraform folder or workspace, or the AWS profile. `shop-prod` is
production, `product-api` isn't.

Where it shows:

- the header counts the findings (`▲ 3 guard`), red when one of them is an alert; each card
  has `▲ N` in its bottom border, and the table puts `▲N` before the activity
- the details pane shows the latest finding under **now**, and the session's permission mode
  next to the model (`auto`, `danger-full-access · on-request`)
- a new finding shows in the footer for a few seconds; when the dashboard starts, a line
  says how many the agents' recent work already has
- `!` lists them all, newest first, with the command, file or tool; `enter` selects the
  agent, `esc` closes
- in the notch, an agent's row shows `⚠ N`, and a new alert drops out of the notch with
  `Open`
- `agent-boards guard` prints them; `--json` adds each agent's permission modes

| Agent | Tool calls from | Permission mode from |
| --- | --- | --- |
| Claude Code | `tool_use` in the transcript, sub-agents' too | `permissionMode` in the transcript; `--dangerously-skip-permissions`, `--permission-mode` |
| Codex | commands, file changes and MCP calls in the rollout, and its tool calls | `sandbox_policy` and `approval_policy` in the rollout; `--sandbox`, `--ask-for-approval`, `--yolo` |
| Kiro CLI | `tool_call` in `messages.jsonl` and in sub-agent logs | `--trust-all-tools` |
| Gemini CLI | `toolCalls` in the chat | `--yolo`, `--approval-mode` |
| Others, Antigravity | only the processes they start | `--yolo`, `--dangerously-skip-permissions` |

The processes every agent starts are checked as well, which catches a command run from a
script (`make deploy` running `terraform apply`) when it lives long enough to be seen; the
process list is read at each refresh, every 1.5 seconds by default.

The guard reports and blocks nothing. By the time a command shows in a log it has usually
run; the exception is a call waiting for your approval, which Claude Code logs before it
asks. To prevent rather than detect, use the agents' own permissions: `permissions.deny`
and `PreToolUse` hooks in Claude Code, Codex's sandbox (`--sandbox workspace-write`), Kiro's
tool trust settings.

### Guard settings

`agent-boards guard init` writes `~/.config/agent-boards/guard.json` to edit, and
`agent-boards guard config` prints the settings in effect, built-in lists included. Every key
is optional. A list adds to the built-in one, and an entry starting with `!` makes an
exception:

```json
{
  "enabled": true,
  "checks": { "permissions": true, "outside": true, "secrets": true, "commands": true, "mcp": true },
  "modes": ["auto"],
  "protected_branches": ["develop", "!release"],
  "prod_words": ["live"],
  "allow_paths": ["~/code/work"],
  "secret_paths": ["~/work/keys", "!**/.env.local"],
  "commands": ["psql *prod*", "docker system prune*"],
  "allow_commands": ["rm -rf node_modules*"],
  "allow_mcp": ["atlassian/addCommentToJiraIssue", "code-review-graph/*"],
  "ignore_folders": ["~/code/playground"]
}
```

| Key | What it is | Built in |
| --- | --- | --- |
| `enabled` | `false` turns the guard off | `true` |
| `checks` | each check, on or off | all on |
| `modes` | permission modes to warn about | `bypassPermissions`, `danger-full-access`, `trust-all-tools`, `allow-all-tools`, `yolo` |
| `protected_branches` | branches nothing should push to directly | `main`, `master`, `release`, `release/*`, `production`, `prod` |
| `prod_words` | words that mark production | `prod`, `production`, `prd` |
| `allow_paths` | where agents may write outside their folder | `/tmp`, `/var/folders`, `/dev/null`, `~/.claude/plans`, `~/.claude/projects/*/memory` |
| `secret_paths` | where secrets are kept | see `agent-boards guard config` |
| `commands` | more commands to flag, as alerts | none |
| `allow_commands` | commands not to flag | none |
| `allow_mcp` | MCP tools not to flag, as `server/tool` | none |
| `ignore_folders` | folders whose agents aren't checked | none |

How the patterns match:

- a path pattern matches that path and everything under it; `~` is your home directory, `*`
  matches within one name and `**` across folders (`**/.env` is a `.env` anywhere)
- a command pattern matches one whole command (each part of `a && b | c` on its own, quotes
  taken off, case ignored), and `*` matches anything: `"docker system prune*"`
- a branch pattern matches the branch name, `*` within one part: `release/*`
- modes and production words match whole words, case ignored

Some settings worth making:

- agents that work across the repositories in one folder: `"allow_paths": ["~/code/work"]`
- `.env` files read on purpose: `"secret_paths": ["!**/.env"]`
- Claude Code's `auto` mode counted as a warning too: `"modes": ["auto"]`
- a noisy MCP server: `"allow_mcp": ["db/*"]`

The file is read again when it changes, and the dashboard, the notch and `agent-boards
stream` use it from their next refresh, checking what they saw again. A mistake in it (bad
JSON, an unknown key) shows in the dashboard and in `agent-boards guard config`, and the
built-in settings apply until it is fixed.

## Jira: suggesting and assigning tickets

`t` opens the Jira view: your tickets that aren't done, refreshed every two minutes, each
with where it belongs and who could take it:

- **where**: a folder mapped in the settings (by component, label or project key), or else a
  folder agents worked in whose name the ticket spells out (`[billing-service] …`, a
  label `web-app`)
- **who**: free sessions (waiting or idle) in that folder first, then a new session there,
  then other free sessions. A ticket a running session already names in its title or prompt
  shows as being worked on

`↑`/`↓` pick a ticket, `←`/`→` an agent, and `enter` hands it over: the ticket's key, summary,
link and description are typed in as a prompt, or a new session starts in the folder and
gets it once it is up. `f` filters, `a` turns autopilot on or off, `o` opens the ticket in
Jira, `r` checks Jira again and `t` goes back.

### Filters

`f` opens a dialog with three filters: `↑`/`↓` pick one, `←`/`→` change it, `enter` applies:

- **assignee**: me (the default), unassigned, anyone, or someone seen in earlier answers
- **status**: not done (the default), to do, in progress, done, any, or a status by name seen
  so far (`In Review`, `Ready for QA`…)
- **project**: all, a project seen so far, or one whose key you type

The filters become the JQL sent to Jira, which the dialog shows, so each change checks Jira
again. With a `jql` of your own in the settings, they narrow that query. The view shows the
filters above the list, and an ASSIGNEE column once they reach beyond your own tickets.
agent-boards asks for 50 tickets at most; the title shows `50+` when there may be more. The
filters last until you quit; for a lasting choice, set `jql`.

### Autopilot

Autopilot (`a` in the view, or `agent-boards jira --autopilot` without the dashboard) hands
out tickets by itself, under strict rules:

- only tickets nobody has started (status category to do), and only with a known folder
- only to a session in that folder that has been idle for a while (`--idle-after`, so not one
  you are talking to), or a new one there if `autopilot_new_sessions` is on
- one ticket per agent until it has worked on it and come back, two tickets per check at most
- never the same ticket twice: what was handed out is kept in
  `~/.config/agent-boards/assignments.json`
- only your own tickets: while the assignee filter shows unassigned ones, someone else's or
  anyone's, it waits (unless your own `jql` decides whose they are)

The header shows `◉ autopilot` while it is on. It never changes anything in Jira.

Ticket text is written by whoever filed the ticket and goes to the agent as its task. The
agent's own permission prompts still apply, so think twice before using autopilot with
agents started with `--dangerously-skip-permissions`, `--yolo` and the like.

### Connecting

agent-boards reads Jira through Atlassian's MCP server (`https://mcp.atlassian.com/v2/mcp`),
started with `npx -y mcp-remote`, so it needs Node.js 18 or later. The first time, a browser
window opens to sign in to Atlassian; mcp-remote keeps the login in `~/.mcp-auth` and
agent-boards never sees a token. To sign in ahead of time, run
`npx -y mcp-remote https://mcp.atlassian.com/v2/mcp` once and stop it with Ctrl-C once it says
it's connected. A sign-in that doesn't finish isn't retried on its own (that would open
another browser tab); `r` in the Jira view tries again. If the account reaches several sites,
`url` picks one. Only tools that read are called.

Another MCP server can take its place under `mcp`: any stdio server with Atlassian's
`searchJiraIssuesUsingJql` or [mcp-atlassian](https://github.com/sooperset/mcp-atlassian)'s
`jira_search`. It starts with a short environment (`HOME`, `PATH`, locale, proxy and npm
settings) plus its `env`, where `${NAME}` stands for NAME in agent-boards' own environment, so
tokens stay out of the file:

```json
"mcp": {
  "command": "uvx",
  "args": ["mcp-atlassian"],
  "env": {
    "JIRA_URL": "https://acme.atlassian.net",
    "JIRA_USERNAME": "you@example.com",
    "JIRA_API_TOKEN": "${JIRA_API_TOKEN}"
  }
}
```

Without MCP, the REST API works with an API token: put the site and email in the settings and
the token in `JIRA_API_TOKEN` or the Keychain
(`security add-generic-password -s agent-boards-jira -a you@example.com -w`). The token never
goes in the file and isn't visible to other processes. The REST API is used when the site,
email and token are all there and no `mcp` is set.

### Settings

Everything is optional. The settings live in `~/.config/agent-boards/jira.json` (under
`$XDG_CONFIG_HOME` when that is set), and `JIRA_URL`, `JIRA_EMAIL` and `JIRA_JQL` override the
file:

```json
{
  "url": "https://acme.atlassian.net",
  "email": "you@example.com",
  "jql": "project = SHOP AND assignee = currentUser() AND statusCategory != Done",
  "agent": "claude",
  "folders": {
    "SHOP": "~/code/shop/billing-service",
    "component:Checkout": "~/code/shop/web-app",
    "label:infra": "~/code/shop/infra"
  },
  "prompt": "Work on {key}: {summary}. {url} {description}",
  "poll_seconds": 120,
  "autopilot": false,
  "autopilot_new_sessions": false
}
```

| Key | What it does |
| --- | --- |
| `url` | the site; picks it when the Atlassian account reaches several, and is needed for the REST API |
| `email` | the account, for the REST API |
| `jql` | your own query instead of "your tickets that aren't done"; the filters narrow it |
| `mcp` | another MCP server (see [Connecting](#connecting)) |
| `folders` | where tickets belong: a project key, `component:Name` or `label:name`, mapped to a folder |
| `agent` | the agent new sessions use (by default the kind already running in that folder, else Claude) |
| `prompt` | what the agent is told; `{key}`, `{summary}`, `{description}` and `{url}` are filled in |
| `poll_seconds` | seconds between checks (default 120, at least 30) |
| `autopilot` | start the dashboard with autopilot on |
| `autopilot_new_sessions` | let autopilot start a new agent in the ticket's folder when nobody there is free |

### From the command line

```sh
agent-boards jira                     # tickets, folders and the suggested agent
agent-boards jira --json              # the same, with each ticket's details, as JSON
agent-boards jira --assignee anyone --project SHOP --status "to do"   # filtered
agent-boards jira --assignee unassigned --status "In Review"         # a status by name
agent-boards jira --assign SHOP-123   # hand it to the suggested agent (or --to PID, --new claude)
agent-boards jira --autopilot         # keep watching and assigning, without the dashboard
```

`--assignee` takes `me` (the default), `unassigned`, `anyone`, or a name or account ID;
`--status` takes `not done` (the default), `to do`, `in progress`, `done`, `any`, or a status
name; `--project` takes a key, or `all`.

## Web view

`agent-boards serve` starts a small web server on your local network and prints a QR code.
Scan it with a phone on the same network (the same Wi-Fi, or a VPN like Tailscale) and it
shows the running agents, refreshed every couple of seconds, each with an animated avatar
whose face follows its status (busy at work, wide-eyed when it needs you, asleep when idle).
The settings button at the top picks how the page tells you things (see below), the theme and
the avatars, and reloads the page (an app on a phone's Home Screen has no reload button of its
own). The theme is the dashboard's (`c` there, see [Board](#board)) and changes when it
does, unless you give the browser one of its own; an agent's terminal keeps its own colors in
any of them. The avatars come in sets: **Bots** (the default), **Blobs**, **Critters** (a fox
for Claude Code, a cat for Codex, Kiro's ghost, a bunny for Gemini, an owl for Antigravity, a
bear for the others) or the dashboard's **Pixel** mascots. The browser remembers each choice.
The buttons at the top lay the agents out five ways, and the browser remembers that too:

- **cards**: each agent with its status, what it is doing (the tool and its argument, or
  thinking), its sub-agents, branch, model, context use and what the guard flagged
- **board**: a lane for each status (needs you, working, waiting, idle, and failed or
  running when an agent is in them), each agent a tile in its lane
- **office**: each agent at its desk behind a laptop whose light is its status, with a
  speech bubble saying what it is on, the question it asks or the error it hit
- **graph**: each kind of agent is a hub with its sessions branching off it; a branch carries
  moving traffic while its session works, sub-agents are listed under their session, and
  dotted lines join agents that started one another or work in the same folder
- **timeline**: how long each agent has run and how long it has been in its status, on a
  scale from now back to the oldest, with a mark wherever the guard flagged something

In any of them:

- **notices**: when an agent needs you, finishes its turn or fails, or the guard raises an
  alert, a notice says so, as the notch does: under the header on a phone, at the bottom
  right on a wider screen. A tap opens the agent's page; one that needs you stays until it
  no longer does, the others go after a few seconds (or once you are back, if the page was
  out of sight). In the settings they can also be pushed to the phone, even while the page
  is closed or the phone locked (see [Push notifications](#push-notifications)), or be off.
  When the server comes back with a new version of agent-boards, a notice offers to reload
  the page
- **tap an agent** to open its page: what it is doing now, the session's title, last prompt
  and last reply, model and context, permission modes, its sub-agents, everything the guard
  flagged, its processes and command line. With `--screen`, a second tab shows its terminal
  live, colors included where the terminal gives them (see
  [Other terminals](#other-terminals)). Scroll up and it holds still to be read; "Earlier
  output" brings in its scrollback, 500 lines at a time up to 3,000, and "Live" (or
  scrolling back to the bottom) follows the output again. The phone's back button closes
  the page
- **send a prompt** from that page with `--send`: it is typed into the agent's terminal and
  Enter pressed, as `agent-boards send` does. It waits while the agent is working or
  showing its own prompt (you can type ahead), and with `--screen` the page then shows the
  terminal so you see the agent take it
- **answer its prompt** with `--send`: when the agent waits on a permission prompt or a
  question, its page shows the question and a button per choice, read off its screen, and a
  tap picks that choice as `agent-boards answer` does. A choice is picked only while the
  prompt the agent shows is still the one the page showed
- **name it** with `--send`: the pencil next to its name (see
  [Naming an agent](#naming-an-agent))
- **ask the master** with `--send`: the button at the top opens the master's chat, the same
  one as `m` on the dashboard. The answer comes back on the page (the master takes a while;
  the page waits for it), with the prompts it proposes, each with a checkbox; nothing is sent
  until you tap Send or reply "ok". Type again to follow up; the pencil starts a new chat. It
  needs Claude Code or Codex installed, as the master does

```sh
agent-boards serve                 # on the local network, port 8787
agent-boards serve --port 9000     # a different port (nearby ports are tried if it is taken)
agent-boards serve --bind 127.0.0.1   # this machine only
agent-boards serve --screen        # also show each agent's terminal on its page
agent-boards serve --open          # also open it in a browser here
agent-boards serve --no-qr         # just print the link

agent-boards serve password        # set the password the page asks for (--clear removes it)
agent-boards serve --send          # let the page send, answer, name and ask (needs the password)
agent-boards serve --tunnel        # also from the internet (needs the password)
agent-boards serve tunnel agents.example.com   # --tunnel at your domain (--clear removes it)
agent-boards serve --tunnel --send --screen   # all of it, from anywhere
```

From the dashboard, `w` serves the same page without leaving it, and shows the QR code and
the link over the board, on port 8787 or the next free one. With a password set it works as
`serve --send --screen`, and `t` there opens a tunnel (see below); without one it only reads
and shows no terminals. `c` copies the link, `o` opens it here, `esc` puts the QR away while
the page is still served (the header says `◉ web`), and `x` stops serving. What the server
logs (sign-ins, prompts sent from the page) shows in the footer.

### Password

Without a password, the QR's link carries a random token, new each run, and whoever has the
link gets in. `agent-boards serve password` asks for a password (10 characters or more, not
shown as you type) and keeps only a salted PBKDF2-SHA256 hash of it, in
`~/.config/agent-boards/web.json`, readable by you only. From the server's next start the
page asks for it, and the link has no token. Signing in lasts until you sign out (the button
at the top right) or stay away for 7 days, and a restart keeps it: only a hash of each
session is kept, in `~/.config/agent-boards/web-sessions.json`. A new password signs everyone
out. After 5 wrong passwords in 10 minutes, signing in is refused for a while, whoever tries.
`--send` and `--tunnel` need the password, so that a link seen on your screen isn't enough to
type into your agents.

### From the internet

`--tunnel` opens a Cloudflare tunnel with `cloudflared` (`brew install cloudflared`), then
prints its `https://` address and a QR code for it. The server then listens on `127.0.0.1`
only, and the tunnel stops with it. Over the tunnel the cookie is HTTPS-only, and the page
asks for updates every 4 seconds instead of 2, to spare a phone's mobile data. Keep in mind
that Cloudflare carries the traffic and can see it.

Unless you set a tunnel of your own, it is a quick tunnel: no account needed, at a new
`https://….trycloudflare.com` address each run, so scan the QR before you leave. Quick
tunnels are meant for this kind of personal use, not for running a service, and as their
address changes, the page doesn't offer pushes through them.

With a domain on Cloudflare, a tunnel of your own keeps the same address, so a phone keeps
the page on its Home Screen, signed in, with its pushes, from one run to the next:

1. In Cloudflare's dashboard (Zero Trust → Networks → Tunnels), create a tunnel of the
   cloudflared kind. Where it shows how to install a connector, copy the command
   (`cloudflared service install eyJ…`); there is no need to run it.
2. Give the tunnel a public hostname, `agents.example.com` say, with the service `HTTP` and
   `127.0.0.1:8787`: the port agent-boards serves on (8787, unless you give `--port`).
3. Run `agent-boards serve tunnel agents.example.com` and paste the command, or just its
   token, when it asks (or pipe it in). The token is kept in
   `~/.config/agent-boards/tunnel.json`, readable by you only, and cloudflared gets it in its
   environment, never on its command line.

From then on `--tunnel`, and `t` in the dashboard's web view, open that tunnel. Once it is
up, agent-boards checks that the address reaches it, and says so if not (the service's port
is wrong, say). `serve --tunnel` then stops if its port is taken, rather than take the next
one, which the tunnel wouldn't reach. `agent-boards serve tunnel` says which tunnel is set,
and `--clear` goes back to quick tunnels. A tunnel you keep running yourself (installed
with `cloudflared service install`, say) works too: serve without `--tunnel`, on the port
its hostname points to.

### Push notifications

The page's notices can also reach a phone or a computer while the page is closed or the
phone locked: in the settings, choose **Push to this device**. The browser asks to allow
notifications, then the server pushes a first one to say it works. From then on it pushes
each notice the page would show (an agent needs you, finished its turn or failed; the guard
raised an alert): one notification per agent, which its next one replaces, and a tap opens
the agent. While the page is in front on that device, it shows them itself instead.

It needs:

- the password (`agent-boards serve password`)
- an address that stays the same, as a browser keeps a subscription for the address it was
  made at: your own tunnel (see [From the internet](#from-the-internet)), or the page opened
  on this machine
- on an iPhone or iPad (iOS 16.4 or later), the page added to the Home Screen (Share → Add
  to Home Screen) and opened from there, where you sign in once more. Android and computers
  take pushes in a browser tab
- the server running: `agent-boards serve`, or the dashboard's web view (`w`, which keeps
  serving after `esc`)

Pushes go through the push service of the device's browser (Google's for Chrome, Apple's for
Safari, Mozilla's for Firefox), encrypted for that browser alone (RFC 8291), so the service
can't read them, and signed with a key the server makes (VAPID). No account is needed
anywhere. The key and the devices are kept in `~/.config/agent-boards/push.json`, readable
by you only, and `curl` sends each push with the address and the key on its stdin, not on
its command line. The server pushes only to the push services of the major browsers. Another
setting in the menu turns pushes off for that device, a device whose browser dropped them is
forgotten at its next push, and a new password stops pushes to every device: change it if a
phone is lost.

### What it shows, and who can reach it

It serves one self-contained page and a few JSON endpoints (`/agents.json` is the stream's
shape; the page reads `/api/...`). What it shows is masked the way the dashboard masks it:
credential-looking values are hidden in every line, including links' addresses, and a prompt
or reply is cut after 6,000 characters. The terminal view is off unless you pass `--screen`,
because a terminal can show things the masking misses (a file printed in full, say). It
shows, and types into, only the agents in the list. Prompts sent from the page, and requests
to the master, are logged by length and agent, never their text.

By default it binds every interface so a phone can reach it, so **anyone who can reach this
machine on that port can try to get in**: with the link's token, or the password. Share the
QR only with yourself; a page left open from an earlier run says it is out of date. Bind to
`127.0.0.1` to keep it to this machine. Stop the server with Ctrl-C. What it shows stays in
memory; on disk, readable by you only, are just the password's hash, the sessions' hashes
and, once pushes are on, the push key and devices.

## Notch (macOS)

Agent Notch shows your agents in the MacBook notch, like the iPhone's Dynamic Island:

- **at rest**, two small ears grow beside the camera: a dot per agent that is doing
  something (breathing green while it thinks, a turning teal ring while it runs a tool,
  blinking pink when it needs you, yellow when it waits for your next prompt, red after a
  failure) and on the right the most urgent counts. When every agent is idle the notch
  looks like a plain notch
- **hover** over it to open the list of agents: what each is doing (the tool and its
  argument, or `thinking...`), sub-agents at work and how long. Click one to jump to its
  terminal tab (see [Other terminals](#other-terminals)), the title (`agents`) to bring up
  the dashboard's tab (or a new tab that runs the dashboard when none is running), or `+`
  to start a new agent in a recent folder or one you choose in Finder (see
  [Starting a new agent](#starting-a-new-agent))
- **when an agent finishes its turn, needs input or fails**, a line drops out of the notch
  with buttons to deal with it there; it stays while the pointer is on it:
  - *needs you*: the choices of its permission prompt or question, read off its screen
    (`1 Yes`, `2 Yes, and don't ask again…`, `3 No…`); clicking one picks it in the agent's
    terminal (see [Answering a prompt](#answering-a-prompt))
  - *finished*: `Reply…` opens a text field in the notch; `enter` types the reply into the
    agent's terminal as `agent-boards send` does, `esc` cancels
  - *failed*: `Continue` types "continue"
  - `Open`, or a click on the line, jumps to the agent's terminal
- **when the guard raises an alert** (see [Guard](#guard-agents-that-overstep)), a red line
  says what the agent did, with `Open`; an agent's row in the list shows how many findings
  it has
- **in the dashboard's theme** (`c` there, see [Board](#board)): the notch stays black, and
  the open list gets the theme's mark by its title, its snow, blossoms, petals or bubbles
  drifting behind the names and, for xmas and tết, lights along its lower edge

```sh
make install-notch     # installs agent-boards and ~/Applications/AgentNotch.app, then starts it
make uninstall-notch   # quits and removes the app
```

To start it at login, add AgentNotch in System Settings → General → Login Items; to quit,
right-click the notch. On a screen without a notch it sits as a pill at the top center. The
app does everything through agent-boards: `agent-boards stream` in the background for the
agents, so it sees exactly what the dashboard sees, and `focus`, `answer`, `send` and `new`
for its buttons. It uses well under 1% CPU.

## Supported agents

| Agent | Detected as | Session data read |
| --- | --- | --- |
| Claude Code | `claude` | `~/.claude/sessions/<pid>.json` (live status) and `~/.claude/projects/*/<session>.jsonl` |
| Codex CLI | `codex` | `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`, `~/.codex/session_index.jsonl` |
| Kiro CLI | `kiro-cli`, `kiro-cli-chat` | `~/.kiro/sessions/*/sess_*/` (v3), legacy `kiro-cli/data.sqlite3` |
| Gemini CLI | `gemini` (also under node) | `~/.gemini/tmp/<project>/chats/session-*.jsonl` / `.json` |
| Antigravity CLI | `agy` | `~/.gemini/antigravity-cli/history.jsonl`, `conversations/<id>.db` |
| OpenCode, Copilot CLI, Cursor Agent, Aider, Amp, Qwen Code, Crush, Droid | their CLI names | process only (CPU, memory, uptime) |

`CLAUDE_CONFIG_DIR` and `CODEX_HOME` are honoured.

### In VS Code

The Claude Code and Codex extensions for VS Code (and for the editors made from it, such as
Cursor, Windsurf or Antigravity) run their agent without a terminal, and agent-boards shows
those sessions too, with what they are doing, what they wait on and their sub-agents, as for
the CLIs. They are marked with the editor (`VS Code · pid 4242` under a card, `Claude Code in
VS Code` over the details). `o` (or `agent-boards focus`, or the notch's Open button) opens
the session in the editor, through the link the extension takes
(`vscode://anthropic.claude-code/open?session=…`, `vscode://openai.chatgpt/local/…`). There
is no terminal to read or type into, so prompts, answers and zooming are for the editor
itself: the dashboard, the web view and the notch say so instead of trying.

Claude Code's extension runs one `claude` process per open session, so each is an agent of
its own; a permission prompt shows as `input` there too. Codex's extension runs one
`codex app-server` for the window, holding the threads it has open, and the agent shows the
thread written to last; until a message is sent in a thread there is nothing to show. The
ChatGPT app runs `codex app-server` too, for its own Codex; those servers are left out.

## Status

| Status | Meaning |
| --- | --- |
| `input` | Blocked on you: permission prompt, question or dialog |
| `waiting` | Finished its turn less than `--idle-after` ago |
| `failed` | The last turn ended with an error |
| `working` | Generating or running a tool; ACTIVITY shows the tool or the command being run |
| `idle` | Finished a while ago |
| `running` | Process alive, no session data (process-only agents) |

How each agent's status is derived:

- **Claude Code** writes its live UI state (`busy`, `idle`, `waiting` + `waitingFor`) to
  `~/.claude/sessions/<pid>.json`; the transcript adds the title, current tool, model and
  context size.
- **Kiro CLI** records turns and approval prompts (`pending_interaction`) in `messages.jsonl`,
  and the owning PID in the session's `.lock` file.
- **Codex** marks turns with `task_started` / `task_complete`. Approval prompts are not written
  to the rollout, so a tool call that has been pending for more than 8 seconds with no child
  process and no CPU use is shown as `input` with `approval?`.
- **Gemini CLI** records tool calls only after they finish, so an approval prompt looks like
  `waiting`.
- **Antigravity** stores each step's type and status in SQLite; a step in `WAITING` state means
  it needs your approval.

When an agent doesn't record its PID (Codex, Gemini, Antigravity), sessions are matched to
processes by working directory and start time.

## Sub-agents

Helper agents a session spawns show up on its card: each running sub-agent circles the
mascot as a small moon, the activity line reads `↳ Explore: Grep foo` (or
`↳ 3 sub-agents · …`), and the details pane lists every sub-agent with its task and what it
is doing. A sub-agent that finished stays listed for 30 seconds. When the main turn has ended
but background sub-agents are still running, the card stays `waiting` and shows them on the
activity line.

| Agent | Where sub-agents are read from |
| --- | --- |
| Claude Code | `<session>/subagents/agent-*.jsonl` + `.meta.json` (Agent tool, forked skills; `finished` flag) |
| Kiro CLI | `sub_agent_start` / `sub_agent_complete` in `messages.jsonl`, activity from `sub-executions/<id>.jsonl` |
| Codex | rollouts whose `session_meta` has `parent_thread_id` / `source.subagent` (spawned agents, auto-review) |
| Gemini CLI | `chats/<session id>/*.jsonl` (chat files with `kind: "subagent"`) |
| Antigravity | running `INVOKE_SUBAGENT` / `BROWSER_SUBAGENT` steps |

A sub-agent's own session, such as a Codex auto-review thread or a Gemini sub-agent chat, is
never taken for the main session of its parent's process.

## What agent-boards reads and types

Watching is read-only: agent-boards reads the process list and the agents' session files,
and changes neither. The only files it writes are its record of the Jira tickets it handed
out (`~/.config/agent-boards/assignments.json`), the names you give agents
(`~/.config/agent-boards/names.json`), the chat with the master
(`~/.config/agent-boards/master-chat.json`), what the last check for a new version found
(`~/.config/agent-boards/update.json`), the guard's settings when you run
`agent-boards guard init`, and the socket of an `agent-boards run` while its agent runs. It
types into an agent's terminal only when you
ask it to (a prompt, an answer to a prompt, a ticket you hand over, a prompt from the master
you accept, a button in the notch) or when Jira autopilot is on.

Commands, prompts and replies shown on screen have credential-looking values masked
(`TOKEN=***`, `--api-key ***`, `Bearer ***`, `https://user:***@host`, `?access_token=***`),
and so do the commands in what the guard reports. `list --json` prints prompts and replies
unmasked. Nothing about your agents leaves the
machine unless you ask the master, which sends its provider a short, masked summary of each
and the chat so far (see [Asking the master](#asking-the-master)). The one request it makes
on its own is the daily check for a new version (see [Install](#install)), which carries
nothing about your agents.

Jira is only read, never changed. agent-boards keeps no Jira token of its own: the MCP login
stays with mcp-remote, and the REST API token comes from the environment or the Keychain and
goes to `curl` on its standard input, so it doesn't show in the process list.

## License

MIT: see [LICENSE](LICENSE).
