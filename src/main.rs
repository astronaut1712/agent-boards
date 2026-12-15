mod activity;
mod ansi;
mod answer;
mod board;
mod charts;
mod collector;
mod dispatch;
mod editor;
mod filters;
mod graph;
mod guard;
mod guardview;
mod helpview;
mod jira;
mod jsonl;
mod lanes;
mod launch;
mod logs;
mod master;
mod masterview;
mod mcp;
mod model;
mod names;
mod native;
mod newagent;
mod office;
mod output;
mod overview;
mod preview;
mod process;
mod providers;
mod run;
mod send;
mod sprites;
mod theme;
mod themes;
mod tickets;
mod timeline;
mod tui;
mod update;
mod usage;
mod util;
mod view;
mod web;
mod webview;

use std::io::IsTerminal;
use std::path::Path;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use clap::{Parser, Subcommand};

use collector::{Collector, Options};
use model::AgentKind;
use view::Sort;

/// Monitor the AI coding agents running on this machine:
/// Claude Code, Codex, Kiro, Gemini, Antigravity (agy) and more.
#[derive(Parser)]
#[command(name = "agent-boards", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Only show these agents (repeat the flag or separate with commas)
    #[arg(
        short,
        long = "agent",
        value_enum,
        value_delimiter = ',',
        global = true
    )]
    agents: Vec<AgentKind>,

    /// Seconds after a finished turn before an agent is shown as idle instead of waiting
    #[arg(long, default_value_t = 600, global = true)]
    idle_after: u64,

    /// Sort order
    #[arg(short, long, value_enum, default_value_t = Sort::Attention, global = true)]
    sort: Sort,

    /// Dashboard refresh interval in milliseconds
    #[arg(short, long, default_value_t = 1500, global = true)]
    interval: u64,
}

#[derive(Subcommand)]
enum Command {
    /// Live dashboard (default)
    Watch,
    /// Print the running agents once and exit
    #[command(alias = "ls")]
    List {
        /// Print JSON instead of a table
        #[arg(long)]
        json: bool,
    },
    /// Print the agents as one JSON line per refresh, for other programs (the notch app)
    Stream,
    /// Serve a web view of the agents and print a QR code to open it from a phone (see README:
    /// Web view)
    Serve {
        #[command(subcommand)]
        action: Option<ServeAction>,
        /// Port to listen on (0 lets the OS pick); nearby ports are tried if it is taken
        #[arg(long, default_value_t = 8787)]
        port: u16,
        /// Address to bind [default: 0.0.0.0, the local network; 127.0.0.1 with --tunnel]
        #[arg(long)]
        bind: Option<std::net::IpAddr>,
        /// Open the page in a browser on this machine
        #[arg(long)]
        open: bool,
        /// Print the link without the QR code
        #[arg(long)]
        no_qr: bool,
        /// Also show each agent's terminal on its page. Off by default: credential-looking
        /// values are masked, but a terminal can show things the masking misses
        #[arg(long)]
        screen: bool,
        /// Let the page type a prompt into an agent that waits for one, answer an agent's
        /// permission prompt, name agents and ask the master. Needs a password
        #[arg(long)]
        send: bool,
        /// Also reach it from the internet, through a Cloudflare tunnel: a quick one (cloudflared,
        /// no account; a new address each run), or your own (`serve tunnel`). Needs a password
        #[arg(long)]
        tunnel: bool,
    },
    /// Bring the terminal tab that hosts an agent to the front (tmux, WezTerm, Terminal, iTerm2,
    /// Ghostty, kitty; with `agent-boards run`, its terminal app). Without a PID, the
    /// dashboard's tab, or a new tab that runs the dashboard when none is running
    Focus {
        /// PID of the agent, as shown by `agent-boards list`
        pid: Option<u32>,
        /// Only show which tab would come to the front
        #[arg(long)]
        dry_run: bool,
    },
    /// Jira tickets and which agent could take each (see README: Jira)
    Jira {
        /// Print JSON instead of a table
        #[arg(long)]
        json: bool,
        /// Hand this ticket to its first suggested agent (or the one given with --to/--new)
        #[arg(long, value_name = "KEY")]
        assign: Option<String>,
        /// With --assign: the PID of a free agent to give it to
        #[arg(long, requires = "assign")]
        to: Option<u32>,
        /// With --assign: start this agent in the ticket's folder for it
        #[arg(long, value_enum, requires = "assign", conflicts_with = "to")]
        new: Option<AgentKind>,
        /// Keep watching and hand new tickets to free agents in their folder
        #[arg(long, conflicts_with = "assign")]
        autopilot: bool,
        /// Whose tickets: me, unassigned, anyone, or a name or account ID [default: me]
        #[arg(long, value_name = "WHO")]
        assignee: Option<String>,
        /// Which: "not done", "to do", "in progress", done, any, or a status name [default:
        /// not done]
        #[arg(long)]
        status: Option<String>,
        /// Only this project (its key, or "all")
        #[arg(long)]
        project: Option<String>,
    },
    /// Start an agent in a new terminal tab (tmux or WezTerm, else Terminal.app)
    New {
        /// Which agent to start
        #[arg(value_enum, required_unless_present = "list")]
        agent: Option<AgentKind>,
        /// Folder to start it in (default: the current one)
        dir: Option<std::path::PathBuf>,
        /// Run this instead of the agent's usual command (e.g. "claude --model opus")
        #[arg(long)]
        command: Option<String>,
        /// Print the agents and recent folders to choose from as JSON, and exit
        #[arg(long)]
        list: bool,
    },
    /// Run an agent so agent-boards can read and type into it in any terminal app (VS Code,
    /// Warp, Alacritty...), as in tmux or WezTerm: `agent-boards run claude`
    Run {
        /// The command to run, and its arguments
        #[arg(
            required = true,
            num_args = 1..,
            trailing_var_arg = true,
            allow_hyphen_values = true
        )]
        command: Vec<String>,
    },
    /// Type a prompt into a waiting agent's terminal (tmux, WezTerm, Terminal, iTerm2, Ghostty,
    /// kitty or `agent-boards run`) and press Enter
    Send {
        /// PID of the agent, as shown by `agent-boards list`
        pid: u32,
        /// The prompt to send
        #[arg(required = true, num_args = 1.., trailing_var_arg = true)]
        text: Vec<String>,
        /// Send even if the agent is working or showing its own prompt
        #[arg(long)]
        force: bool,
        /// Only show which terminal pane would receive the text
        #[arg(long)]
        dry_run: bool,
    },
    /// Answer an agent's permission prompt or question: list the choices it shows, or pick one
    Answer {
        /// PID of the agent, as shown by `agent-boards list`
        pid: u32,
        /// The choice to pick: its number, or its letter in a [y/n] prompt. Without it, the
        /// choices are listed
        choice: Option<String>,
        /// List the choices as JSON
        #[arg(long)]
        json: bool,
        /// Go ahead even if agent-boards doesn't see the agent waiting on a prompt
        #[arg(long)]
        force: bool,
    },
    /// Ask the master about the running agents, or give it work to hand to the right agent
    Ask {
        /// What to ask, or what should be done, in your own words
        #[arg(required = true, num_args = 1.., trailing_var_arg = true)]
        request: Vec<String>,
        /// Send what the master proposes without asking first
        #[arg(long)]
        yes: bool,
        /// Print the master's answer and proposals as JSON, and send nothing
        #[arg(long, conflicts_with = "yes")]
        json: bool,
        /// Which agent CLI answers: claude or codex (default: master.json, else Claude Code
        /// if installed, else Codex)
        #[arg(long, value_name = "AGENT")]
        master: Option<String>,
        /// The model it answers with
        #[arg(long)]
        model: Option<String>,
    },
    /// What the guard flagged: agents that skip approvals, write outside their folder, touch
    /// secrets, run risky commands or MCP tools that change things (see README: Guard)
    Guard {
        #[command(subcommand)]
        action: Option<GuardAction>,
        /// Print JSON instead of a table
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ServeAction {
    /// Set the password the page asks for, kept as a hash in ~/.config/agent-boards/web.json.
    /// --tunnel and --send need one
    Password {
        /// Remove it: the page goes back to the link with a token
        #[arg(long)]
        clear: bool,
    },
    /// Use a Cloudflare tunnel of your own for --tunnel and the dashboard's `t`, at your domain's
    /// HOSTNAME, an address that stays the same (pushes need one). Asks for the tunnel's token,
    /// or reads it from stdin. Without HOSTNAME, says which tunnel is set
    Tunnel {
        /// The public hostname the tunnel has in Cloudflare, e.g. agents.example.com
        hostname: Option<String>,
        /// Remove it: back to quick tunnels, at a new address each run
        #[arg(long, conflicts_with = "hostname")]
        clear: bool,
    },
}

#[derive(Subcommand)]
enum GuardAction {
    /// Write the settings file (~/.config/agent-boards/guard.json), to edit
    Init {
        /// Replace the file if there is one
        #[arg(long)]
        force: bool,
    },
    /// Print the settings in effect: the built-in lists with yours added
    Config,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let opts = Options {
        kinds: cli.agents.clone(),
        // Clamped so an absurd value can't overflow chrono's duration range.
        idle_after: chrono::Duration::seconds(cli.idle_after.min(100 * 365 * 86_400) as i64),
    };

    let interactive = std::io::stdout().is_terminal();
    match cli.command {
        Some(Command::List { json }) => list(opts, json, cli.sort),
        Some(Command::Stream) => stream(opts, Duration::from_millis(cli.interval.max(200))),
        Some(Command::Serve {
            action: Some(ServeAction::Password { clear }),
            ..
        }) => web::set_password(clear),
        Some(Command::Serve {
            action: Some(ServeAction::Tunnel { hostname, clear }),
            ..
        }) => web::configure_tunnel(hostname.as_deref(), clear),
        Some(Command::Serve {
            action: None,
            port,
            bind,
            open,
            no_qr,
            screen,
            send,
            tunnel,
        }) => web::serve(
            opts,
            web::Serve {
                bind,
                port,
                interval: Duration::from_millis(cli.interval.max(200)),
                open,
                no_qr,
                screen,
                send,
                tunnel,
            },
        ),
        Some(Command::Focus { pid, dry_run }) => focus(opts, pid, dry_run),
        Some(Command::Run { command }) => run::run(&command),
        Some(Command::New {
            agent,
            dir,
            command,
            list,
        }) => new_agent(opts, agent, dir, command, list),
        Some(Command::Jira {
            json,
            assign,
            to,
            new,
            autopilot,
            assignee,
            status,
            project,
        }) => jira_command(
            opts,
            json,
            assign,
            (to, new),
            autopilot,
            Narrow {
                assignee,
                status,
                project,
            },
        ),
        Some(Command::Send {
            pid,
            text,
            force,
            dry_run,
        }) => send_prompt(opts, pid, &text.join(" "), force, dry_run),
        Some(Command::Answer {
            pid,
            choice,
            json,
            force,
        }) => answer_prompt(opts, pid, choice, json, force),
        Some(Command::Ask {
            request,
            yes,
            json,
            master,
            model,
        }) => ask_master(opts, &request.join(" "), yes, json, (master, model)),
        Some(Command::Guard { action, json }) => guard_command(opts, action, json),
        // The dashboard needs a terminal; fall back to a table when piped.
        _ if !interactive => list(opts, false, cli.sort),
        _ => tui::run(opts, Duration::from_millis(cli.interval.max(200)), cli.sort),
    }
}

fn list(opts: Options, json: bool, sort: Sort) -> Result<()> {
    let mut collector = Collector::new(opts);
    collector.prime();
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(250)));
    let snapshot = collector.collect();
    if json {
        output::print_json(&snapshot, sort)
    } else {
        output::print_table(&snapshot, sort)
    }
}

/// Keeps collecting and prints a JSON line per snapshot until stdout closes.
fn stream(opts: Options, interval: Duration) -> Result<()> {
    let mut collector = Collector::new(opts);
    collector.prime();
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(250)));
    // A newer version, for the notch app to tell about.
    let (tx, updates) = std::sync::mpsc::channel();
    update::watch(tx);
    let mut newer = None;
    let mut out = std::io::stdout().lock();
    loop {
        let snapshot = collector.collect();
        while let Ok(u) = updates.try_recv() {
            newer = Some(u);
        }
        // Read each time, so a `c` in the dashboard reaches the notch at its next line.
        let theme = tui::remembered_theme();
        if let Err(e) = output::write_stream(&mut out, &snapshot, newer.as_ref(), theme) {
            // The reader went away: that's how a stream ends.
            if e.kind() == std::io::ErrorKind::BrokenPipe {
                return Ok(());
            }
            return Err(e.into());
        }
        std::thread::sleep(interval);
    }
}

/// Brings the terminal pane that hosts an agent to the front, or the editor that runs it.
fn focus(opts: Options, pid: Option<u32>, dry_run: bool) -> Result<()> {
    let Some(pid) = pid else {
        return focus_dashboard(dry_run);
    };
    let pane = match send::locate(pid) {
        Ok(pane) => pane,
        Err(e) => {
            // Without a terminal it may run in an editor, which opens it.
            let snapshot = Collector::new(opts).collect();
            let found = snapshot.agents.iter().find_map(|a| {
                let ed = a.editor.as_ref().filter(|_| a.pid == pid)?;
                Some((a, ed))
            });
            let Some((a, ed)) = found else {
                return Err(e);
            };
            if dry_run {
                println!("would open it in {}", ed.name);
                return Ok(());
            }
            let what = editor::open(a)?;
            println!("opened {what}");
            return Ok(());
        }
    };
    if dry_run {
        println!("would focus {}", pane.describe());
        return Ok(());
    }
    send::focus(&pane)?;
    println!("focused {}", pane.describe());
    Ok(())
}

/// `focus` without a pid: the dashboard's tab (the newest one's, when several run), or a new
/// tab that runs the dashboard.
fn focus_dashboard(dry_run: bool) -> Result<()> {
    let mut failed = None;
    for pid in dashboards() {
        match send::locate(pid) {
            Ok(pane) if dry_run => {
                println!(
                    "would focus the dashboard (pid {pid}) in {}",
                    pane.describe()
                );
                return Ok(());
            }
            Ok(pane) => {
                send::focus(&pane)?;
                println!("focused the dashboard (pid {pid}) in {}", pane.describe());
                return Ok(());
            }
            Err(e) => {
                failed.get_or_insert((pid, e));
            }
        }
    }
    // One runs where its tab can't be found: a second one wouldn't help.
    if let Some((pid, e)) = failed {
        bail!("the dashboard (pid {pid}) can't be brought to the front: {e:#}");
    }
    if dry_run {
        println!("no dashboard is running: would start one in a new tab");
        return Ok(());
    }
    let launched = launch::board()?;
    println!("started the dashboard in a new {}", launched.place);
    Ok(())
}

/// The dashboards running on this machine, newest first.
fn dashboards() -> Vec<u32> {
    let me = std::process::id();
    let mut found: Vec<(u64, u32)> = process::Scanner::new()
        .scan()
        .into_values()
        .filter(|p| p.pid != me && is_dashboard(&p.cmd, p.exe.as_deref()))
        .map(|p| (p.start_time, p.pid))
        .collect();
    found.sort_unstable_by(|a, b| b.cmp(a));
    found.into_iter().map(|(_, pid)| pid).collect()
}

/// Whether a command line runs agent-boards' dashboard: agent-boards with no command, or
/// `watch`.
fn is_dashboard(cmd: &[String], exe: Option<&Path>) -> bool {
    let ours = |p: &Path| p.file_name().is_some_and(|n| n == "agent-boards");
    let named = exe.is_some_and(ours) || cmd.first().is_some_and(|a| ours(Path::new(a)));
    named
        && !cmd.is_empty()
        && matches!(
            Cli::try_parse_from(cmd).map(|c| c.command),
            Ok(None | Some(Command::Watch))
        )
}

/// `agent-boards guard`: what the guard flags in the running agents' recent logs and
/// processes; `init` and `config` for its settings.
fn guard_command(opts: Options, action: Option<GuardAction>, json: bool) -> Result<()> {
    use guard::Config;
    let path = Config::path();
    let shown = util::short_path(&path);
    match action {
        Some(GuardAction::Init { force }) => {
            if path.exists() && !force {
                bail!("{shown} is there already; `--force` replaces it");
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let text = serde_json::to_string_pretty(&Config::default())?;
            std::fs::write(&path, format!("{text}\n"))?;
            println!(
                "wrote {shown}. Each list adds to the built-in one (`agent-boards guard config` \
                 shows them all), and an entry starting with `!` makes an exception."
            );
            return Ok(());
        }
        Some(GuardAction::Config) => {
            let config = Config::load()?;
            match &config {
                Some(_) => eprintln!("# {shown}, with the built-in lists"),
                None => eprintln!(
                    "# the built-in settings; `agent-boards guard init` writes {shown} to edit"
                ),
            }
            let effective = config.unwrap_or_default().effective();
            println!("{}", serde_json::to_string_pretty(&effective)?);
            return Ok(());
        }
        None => {}
    }
    let mut collector = Collector::new(opts);
    collector.prime();
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(250)));
    let snapshot = collector.collect();
    if let Some(e) = &snapshot.guard_error {
        eprintln!("guard settings: {e} (the built-in settings are used)");
    }
    if json {
        output::print_guard_json(&snapshot)
    } else {
        output::print_guard(&snapshot)
    }
}

fn new_agent(
    opts: Options,
    agent: Option<AgentKind>,
    dir: Option<std::path::PathBuf>,
    command: Option<String>,
    list: bool,
) -> Result<()> {
    let running = Collector::new(opts).collect().agents;
    if list {
        #[derive(serde::Serialize)]
        struct Choice {
            kind: AgentKind,
            name: &'static str,
            command: String,
        }
        #[derive(serde::Serialize)]
        struct Options {
            agents: Vec<Choice>,
            folders: Vec<launch::Folder>,
        }
        let agents = launch::available(&running)
            .into_iter()
            .map(|kind| Choice {
                kind,
                name: kind.display_name(),
                command: launch::default_command(kind, &running),
            })
            .collect();
        let mut folders = launch::folders(&running);
        folders.truncate(40);
        let out = Options { agents, folders };
        println!("{}", serde_json::to_string(&out)?);
        return Ok(());
    }
    let Some(kind) = agent else {
        bail!("which agent? e.g. `agent-boards new claude ~/code/app`");
    };
    let dir = match dir {
        Some(d) => d,
        None => std::env::current_dir()?,
    };
    let dir = dir.canonicalize().unwrap_or(dir);
    let command = command.unwrap_or_else(|| launch::default_command(kind, &running));
    let launched = launch::spawn(&dir, &command)?;
    println!(
        "started `{command}` in {} ({})",
        util::short_path(&dir),
        launched.place
    );
    Ok(())
}

fn send_prompt(opts: Options, pid: u32, text: &str, force: bool, dry_run: bool) -> Result<()> {
    let snapshot = Collector::new(opts).collect();
    let agent = snapshot
        .agents
        .iter()
        .find(|a| a.pid == pid)
        .ok_or_else(|| anyhow!("no running agent with pid {pid}; see `agent-boards list`"))?;
    let who = format!("{} · {} (pid {pid})", agent.kind.label(), agent.name());
    if !force && let Some(why) = send::refusal(agent.status) {
        bail!("{who} {why}; use --force to send anyway");
    }
    let pane = send::locate(pid)?;
    if dry_run {
        println!("would send to {who} via {}", pane.describe());
        return Ok(());
    }
    send::send(&pane, text)?;
    println!("sent to {who} via {}", pane.describe());
    Ok(())
}

/// Lists the choices of the prompt an agent shows, or picks one.
fn answer_prompt(
    opts: Options,
    pid: u32,
    choice: Option<String>,
    json: bool,
    force: bool,
) -> Result<()> {
    let snapshot = Collector::new(opts).collect();
    let agent = snapshot.agents.iter().find(|a| a.pid == pid);
    let who = agent.map_or_else(
        || format!("pid {pid}"),
        |a| format!("{} · {} (pid {pid})", a.kind.label(), a.name()),
    );
    // Keys meant for a prompt would land in the agent's input box (or interrupt it)
    // when it isn't showing one.
    if !force {
        let agent = agent
            .ok_or_else(|| anyhow!("no running agent with pid {pid}; see `agent-boards list`"))?;
        if agent.status != model::Status::Input {
            bail!("{who} isn't waiting on a prompt; use --force to go ahead anyway");
        }
    }
    let pane = send::locate(pid)?;
    let Some(key) = choice else {
        let prompt = answer::read(&send::screen(&pane)?);
        if json {
            println!("{}", serde_json::to_string(&prompt)?);
            return Ok(());
        }
        let Some(prompt) = prompt else {
            bail!("{who} shows no prompt with choices");
        };
        println!(
            "{who} asks: {}",
            prompt.question.as_deref().unwrap_or("(no question shown)")
        );
        for c in &prompt.choices {
            let mark = if c.selected { "❯" } else { " " };
            println!("  {mark} {}  {}", c.key, c.label);
        }
        return Ok(());
    };
    let picked = answer::pick(&pane, &key)?;
    println!("answered {who}: {}", picked.label);
    Ok(())
}

/// Asks the master; shows its answer and proposals, and sends those once you say so.
fn ask_master(
    opts: Options,
    request: &str,
    yes: bool,
    json: bool,
    (agent, model): (Option<String>, Option<String>),
) -> Result<()> {
    use std::io::Write;
    let mut collector = Collector::new(opts);
    collector.prime();
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(250)));
    let agents = collector.collect().agents;
    let mut settings = master::Settings::load()?;
    if agent.is_some() {
        settings.agent = agent;
    }
    if model.is_some() {
        settings.model = model;
    }
    let master = master::Master::pick(&settings)?;
    if std::io::stderr().is_terminal() {
        eprintln!("asking the master ({})…", master.describe());
    }
    let plan = master.ask(request, &[], &agents, &launch::folders(&agents))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(());
    }
    println!("{}", plan.answer);
    if plan.steps.is_empty() {
        return Ok(());
    }
    println!();
    for (i, step) in plan.steps.iter().enumerate() {
        println!("{}. → {}", i + 1, step.to.describe());
        for line in util::wrap(&step.prompt, 88) {
            println!("     {line}");
        }
        if let Some(why) = &step.blocked {
            println!("     ✕ can't send now: {why}");
        }
    }
    let ready: Vec<&master::Step> = plan.steps.iter().filter(|s| s.blocked.is_none()).collect();
    if ready.is_empty() {
        return Ok(());
    }
    if !yes {
        if !std::io::stdin().is_terminal() {
            println!("\nNothing sent: run with --yes to send.");
            return Ok(());
        }
        let what = match ready.len() {
            1 => "it".to_owned(),
            n => format!("these {n}"),
        };
        print!("\nSend {what}? [y/N] ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !matches!(line.trim().to_lowercase().as_str(), "y" | "yes") {
            return Ok(());
        }
    }
    let mut handoffs = launch::Handoffs::default();
    for step in ready {
        match master::send(step, &agents, &mut handoffs) {
            Ok(done) => println!("{done}"),
            Err(e) => eprintln!("✕ {}: {e:#}", step.to.describe()),
        }
    }
    // A new agent gets its prompt once it is up.
    let until = std::time::Instant::now() + Duration::from_secs(100);
    while handoffs.len() > 0 && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_secs(2));
        let agents = collector.collect().agents;
        for done in handoffs.poll(&agents) {
            match master::report(&done) {
                (text, false) => println!("{text}"),
                (text, true) => eprintln!("✕ {text}"),
            }
        }
    }
    Ok(())
}

/// `jira --assignee/--status/--project`, as given.
struct Narrow {
    assignee: Option<String>,
    status: Option<String>,
    project: Option<String>,
}

fn jira_command(
    opts: Options,
    json: bool,
    assign: Option<String>,
    (to, new): (Option<u32>, Option<AgentKind>),
    autopilot: bool,
    narrow: Narrow,
) -> Result<()> {
    use dispatch::{Candidate, Dispatcher};
    let mut collector = Collector::new(opts);
    collector.prime();
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(250)));
    let mut d = Dispatcher::new();
    if let Some(e) = &d.error {
        bail!("{e}");
    }
    let mut filters = d.filters.clone();
    if let Some(a) = &narrow.assignee {
        filters.assignee = jira::Assignee::parse(a);
    }
    if let Some(s) = &narrow.status {
        filters.status = jira::Statuses::parse(s);
    }
    if let Some(p) = &narrow.project {
        filters.project = jira::Filters::project(p);
    }
    d.set_filters(filters);
    if autopilot && !d.autopilot_ok() {
        bail!(
            "autopilot only hands out your own tickets: leave out --assignee, or use --assignee me"
        );
    }
    d.active = true;
    // Waits for the first answer from Jira; a first sign-in in the browser can take minutes.
    let mut agents = collector.collect().agents;
    let started = std::time::Instant::now();
    let mut told = false;
    loop {
        d.tick(&agents);
        if d.fetched.is_some() {
            break;
        }
        if let Some(e) = &d.error {
            bail!("{e}");
        }
        if !told && let Some(address) = mcp::signing_in() {
            told = true;
            eprintln!("Sign in to Atlassian in the browser window that opened.");
            if !address.is_empty() {
                eprintln!("If none did, open: {address}");
            }
        }
        if started.elapsed() > Duration::from_secs(600) {
            bail!("Jira didn't answer within ten minutes");
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    if let Some(key) = assign {
        let plan = d
            .plans
            .iter()
            .find(|p| p.ticket.key.eq_ignore_ascii_case(&key))
            .ok_or_else(|| anyhow!("{key} isn't among the tickets the JQL finds"))?
            .clone();
        let who = match (to, new) {
            (Some(pid), _) => plan
                .candidates
                .iter()
                .find(|c| matches!(c, Candidate::Agent { pid: p, .. } if *p == pid))
                .cloned()
                .ok_or_else(|| anyhow!("pid {pid} isn't a free agent"))?,
            (None, Some(kind)) => {
                let (dir, _) = plan
                    .folder
                    .clone()
                    .ok_or_else(|| anyhow!("no folder known for {key}: map it in jira.json"))?;
                Candidate::New { kind, dir }
            }
            (None, None) => plan
                .folder
                .as_ref()
                .and(plan.candidates.first())
                .cloned()
                .ok_or_else(|| anyhow!("no folder or free agent for {key}: use --to PID"))?,
        };
        let note = d.assign(&plan.ticket.key, &who, &agents, false);
        if note.error {
            bail!("{}", note.text);
        }
        println!("{}", note.text);
        // A new session gets the ticket once it is up.
        if matches!(who, Candidate::New { .. }) {
            let until = std::time::Instant::now() + Duration::from_secs(100);
            while std::time::Instant::now() < until && d.pending_starts() > 0 {
                std::thread::sleep(Duration::from_secs(2));
                agents = collector.collect().agents;
                for n in d.tick(&agents) {
                    println!("{}", n.text);
                }
            }
        }
        return Ok(());
    }

    if autopilot {
        d.autopilot = true;
        println!(
            "autopilot: watching `{}` every {}s; Ctrl-C stops",
            d.jql(),
            d.config.as_ref().map_or(120, |c| c.poll().as_secs())
        );
        loop {
            agents = collector.collect().agents;
            for n in d.tick(&agents) {
                let at = chrono::Local::now().format("%H:%M:%S");
                if n.error {
                    eprintln!("{at} ✕ {}", n.text);
                } else {
                    println!("{at} {}", n.text);
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    if json {
        #[derive(serde::Serialize)]
        struct Row<'a> {
            ticket: &'a jira::Ticket,
            folder: Option<&'a std::path::Path>,
            why: Option<&'a str>,
            working: Option<&'a str>,
            assigned: Option<&'a dispatch::Assignment>,
            candidates: Vec<String>,
        }
        let rows: Vec<Row> = d
            .plans
            .iter()
            .map(|p| Row {
                ticket: &p.ticket,
                folder: p.folder.as_ref().map(|(f, _)| f.as_path()),
                why: p.folder.as_ref().map(|(_, w)| w.as_str()),
                working: p.working.as_ref().map(|(_, w)| w.as_str()),
                assigned: d.ledger.of(&p.ticket.key),
                candidates: p.candidates.iter().map(Candidate::describe).collect(),
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    if d.plans.is_empty() {
        println!("No tickets match `{}`.", d.jql());
        return Ok(());
    }
    // Whose they are only says something when they aren't all yours.
    let whose = d.filters.assignee != jira::Assignee::Me;
    for p in &d.plans {
        let folder = p
            .folder
            .as_ref()
            .map(|(f, _)| util::file_name(f))
            .unwrap_or_else(|| "?".into());
        let next = if let Some((_, w)) = &p.working {
            format!("in progress: {w}")
        } else if let Some(a) = d.ledger.of(&p.ticket.key) {
            format!(
                "assigned to {} {}",
                a.kind.label(),
                if a.finished { "(done)" } else { "" }
            )
        } else if p.folder.is_none() {
            "no folder known: map it in jira.json, or --assign with --to".into()
        } else {
            p.candidates
                .first()
                .map(|c| format!("→ {}", c.describe()))
                .unwrap_or_else(|| "no free agent".into())
        };
        let assignee = if whose {
            let name = p.ticket.assignee.as_ref().map_or("-", |a| a.name.as_str());
            format!("{:<18} ", util::truncate(name, 18))
        } else {
            String::new()
        };
        println!(
            "{:<10} {:<12} {assignee}{:<48} {:<22} {}",
            p.ticket.key,
            util::truncate(&p.ticket.status, 12),
            util::truncate(&p.ticket.summary, 48),
            util::truncate(&folder, 22),
            next
        );
    }
    Ok(())
}
