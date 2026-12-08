// Agent Notch: the agents agent-boards sees, in the MacBook notch.
//
// Collapsed, the notch grows two small "ears": a dot per agent on the left (pulsing while it
// thinks, spinning while it runs a tool, blinking when it needs you) and counts on the right.
// Hovering opens the full list; clicking an agent brings its terminal pane to the front. When
// an agent finishes its turn, needs input or fails, the notch peeks out with a line about it
// and buttons to act on it from there: the choices of its prompt (Yes / No…), a reply typed
// in the notch, "continue" after a failure, or a jump to its terminal.
//
// Data comes from `agent-boards stream`, which prints one JSON line per refresh.

import AppKit
import SwiftUI

// MARK: - Data

struct Agent: Decodable, Identifiable, Equatable {
    let pid: Int
    let kind: String
    let name: String
    let project: String
    /// The name it was given in agent-boards; older agent-boards sends none.
    let label: String?
    let status: String
    let doing: String?
    let tool: String?
    let toolKind: String?
    let what: String?
    let since: Int?
    let subagents: Int
    /// What agent-boards' guard flagged, newest first; older agent-boards sends none.
    let findings: [Finding]?
    /// The editor whose extension runs it (`VS Code`) instead of a terminal; older
    /// agent-boards sends none.
    let editor: String?

    var id: Int { pid }
    /// What to call it: the name it was given, else its project.
    var title: String { label ?? project }

    enum CodingKeys: String, CodingKey {
        case pid, kind, name, project, label, status, doing, tool, what, since, subagents, editor
        case toolKind = "tool_kind"
        case findings = "guard"
    }
}

/// Something the guard flagged: a risky command, a file written outside the agent's folder...
struct Finding: Decodable, Equatable, Identifiable {
    let id: String
    /// `alert` or `warn`.
    let level: String
    let check: String?
    let why: String?
    let what: String?
    let at: Int?
}

struct StreamLine: Decodable {
    let at: Int
    let agents: [Agent]
    /// A newer agent-boards, when one is out.
    let update: Update?
    /// The dashboard's theme; older agent-boards sends none.
    let theme: String?
}

/// A newer release of agent-boards, and how to get it.
struct Update: Decodable, Equatable {
    let version: String
    /// Its release page.
    let url: String
    let how: String
}

/// What `agent-boards new --list` offers: agents with their command, and recent folders.
struct Choices: Decodable {
    struct Choice: Decodable, Identifiable {
        let kind: String
        let name: String
        let command: String
        var id: String { kind }
    }

    struct Folder: Decodable, Identifiable {
        let path: String
        let last: String?
        let agents: [String]
        let running: Bool
        var id: String { path }
        var name: String { (path as NSString).lastPathComponent }
        var parent: String {
            let p = (path as NSString).deletingLastPathComponent
            let home = NSHomeDirectory()
            return p.hasPrefix(home) ? "~" + p.dropFirst(home.count) : p
        }
    }

    let agents: [Choice]
    let folders: [Folder]
}

/// A line under the notch for a few seconds; news about an agent comes with buttons.
struct Peek: Equatable, Identifiable {
    let id = UUID()
    let pid: Int
    let status: String
    let title: String
    let detail: String?
    /// The outcome of something done from the notch: no buttons, a click opens the agent.
    var note = false
    /// The editor whose extension runs the agent: it is answered and typed into there.
    var editor: String? = nil
    /// A page a click opens, in place of the agent.
    var url: String? = nil

    /// Input wanted, a finished turn, a failed one or a guard alert, from an agent we can reach.
    var hasActions: Bool {
        !note && pid != 0 && ["input", "waiting", "failed", "guard"].contains(status)
    }
}

/// What `agent-boards answer PID --json` reads off the screen of an agent that needs you.
struct Prompt: Decodable, Equatable {
    struct Choice: Decodable, Identifiable, Equatable {
        let key: String
        let label: String
        let selected: Bool
        var id: String { key }
    }

    let question: String?
    let choices: [Choice]
}

/// The choices for the peek of an agent that needs you.
enum Answers: Equatable {
    case none
    case reading
    case ready(Prompt)
}

struct Counts {
    var input = 0
    var waiting = 0
    var working = 0
    var failed = 0
}

// MARK: - Look

extension Color {
    init(rgb: UInt32) {
        self.init(
            red: Double((rgb >> 16) & 0xff) / 255,
            green: Double((rgb >> 8) & 0xff) / 255,
            blue: Double(rgb & 0xff) / 255)
    }
}

/// The same colors as the terminal dashboard.
enum Palette {
    static func status(_ s: String) -> Color {
        switch s {
        case "input": return Color(rgb: 0xF472B6)
        case "waiting": return Color(rgb: 0xFACC15)
        case "failed": return Color(rgb: 0xF87171)
        case "guard": return Color(rgb: 0xF87171)
        case "working": return Color(rgb: 0x4ADE80)
        case "update": return Color(rgb: 0x60A5FA)
        case "idle": return Color(rgb: 0x64748B)
        default: return Color(rgb: 0x94A3B8)
        }
    }

    static func provider(_ k: String) -> Color {
        switch k {
        case "claude": return Color(rgb: 0xD97757)
        case "codex": return Color(rgb: 0x2DD4BF)
        case "kiro": return Color(rgb: 0xA78BFA)
        case "gemini": return Color(rgb: 0x6091FA)
        case "agy": return Color(rgb: 0x7DD3FC)
        default: return Color(rgb: 0xD4D4D8)
        }
    }

    /// Running a tool.
    static let tool = Color(rgb: 0x2DD4BF)
    static let muted = Color(white: 0.62)
    static let dim = Color(white: 0.42)
}

/// The dashboard's themes (`c` there), which the notch follows. The notch itself stays black,
/// as the camera housing it grows from is: a theme brings its own mark by the title, something
/// drifting through the open list and, for some, lights along its lower edge. The colors of the
/// statuses and the agents stay what they are: they mean something.
enum Theme: String {
    case plain = "default", xmas, tet, sakura, ocean

    /// What drifts through the open list, as in the dashboard (src/themes.rs).
    struct Drift {
        let glyphs: [String]
        let colors: [Color]
        /// Points a second; below 0 they rise.
        let speed: Double
        /// How many at a time.
        let count: Int
        /// How far they sway from side to side, in points.
        let sway: Double
    }

    private static func colors(_ list: UInt32...) -> [Color] { list.map { Color(rgb: $0) } }

    /// The mark by the title: the first of these symbols this macOS has, in this color.
    private var mark: (symbols: [String], color: Color) {
        switch self {
        case .plain: return (["sparkles"], Palette.provider("kiro"))
        case .xmas: return (["snowflake"], Color(rgb: 0xBAE6FD))
        case .tet: return (["fireworks", "sparkles"], Color(rgb: 0xFBBF24))
        case .sakura: return (["camera.macro", "leaf.fill"], Color(rgb: 0xF9A8D4))
        case .ocean: return (["bubbles.and.sparkles", "drop.fill"], Color(rgb: 0x22D3EE))
        }
    }

    var symbol: String {
        mark.symbols.first { NSImage(systemSymbolName: $0, accessibilityDescription: nil) != nil } ?? "sparkles"
    }

    var color: Color { mark.color }

    var drift: Drift? {
        switch self {
        case .plain: return nil
        case .xmas:
            // Text presentation for the snowflake, so it takes the color instead of the emoji's.
            return Drift(glyphs: ["·", "∙", "*", "❄\u{FE0E}"], colors: Theme.colors(0xF1F5F9, 0xBAE6FD, 0xE2E8F0),
                         speed: 22, count: 22, sway: 3)
        case .tet:
            return Drift(glyphs: ["✿", "❀", "·"], colors: Theme.colors(0xFACC15, 0xFBBF24, 0xF472B6),
                         speed: 13, count: 12, sway: 7)
        case .sakura:
            return Drift(glyphs: ["❀", "·", "✿", "∙"], colors: Theme.colors(0xF9A8D4, 0xFBCFE8, 0xF472B6),
                         speed: 11, count: 12, sway: 10)
        case .ocean:
            return Drift(glyphs: ["°", "∘", "·", "○"], colors: Theme.colors(0x67E8F9, 0xA5F3FC, 0x7DD3FC),
                         speed: -10, count: 10, sway: 2.5)
        }
    }

    /// The lights along the lower edge, in turn, and whether they are lanterns (diamonds).
    var lights: (colors: [Color], lanterns: Bool) {
        switch self {
        case .xmas: return (Theme.colors(0xEF4444, 0x22C55E, 0xFACC15, 0x60A5FA), false)
        case .tet: return (Theme.colors(0xEF4444, 0xFBBF24), true)
        default: return ([], false)
        }
    }
}

enum Symbols {
    static func tool(_ kind: String?) -> String {
        switch kind {
        case "shell": return "terminal"
        case "read": return "doc.text"
        case "edit": return "pencil"
        case "search": return "magnifyingglass"
        case "web": return "globe"
        case "agent": return "arrow.triangle.branch"
        default: return "wrench.and.screwdriver"
        }
    }

    static func status(_ a: Agent) -> String {
        switch a.status {
        case "input": return "exclamationmark.bubble.fill"
        case "waiting": return "checkmark.circle.fill"
        case "failed": return "xmark.octagon.fill"
        case "working":
            if a.doing == "tool" { return tool(a.toolKind) }
            if a.doing == "thinking" { return "brain" }
            return "bolt.fill"
        case "idle": return "moon.zzz.fill"
        default: return "circle"
        }
    }
}

func elapsed(since: Int?, now: Date = Date()) -> String? {
    guard let since else { return nil }
    let s = max(0, Int(now.timeIntervalSince1970) - since)
    if s < 60 { return "\(s)s" }
    if s < 3600 { return "\(s / 60)m" }
    if s < 86400 { return String(format: "%dh%02dm", s / 3600, (s % 3600) / 60) }
    return "\(s / 86400)d\((s % 86400) / 3600)h"
}

// MARK: - The agent-boards process

final class Store: ObservableObject {
    @Published private(set) var agents: [Agent] = []
    /// A newer agent-boards, once the stream says one is out.
    @Published private(set) var update: Update?
    /// The dashboard's theme, as the stream says.
    @Published private(set) var theme = Theme.plain
    @Published private(set) var problem: String?
    @Published private(set) var peek: Peek?

    private var loaded = false
    /// Guard findings already seen, so only new alerts drop out of the notch.
    private var flagged = Set<String>()
    private var process: Process?
    private var buffer = Data()
    private var stopping = false
    private var peekEnd: DispatchWorkItem?
    /// Starts that ended before any data came: an old agent-boards without `stream`.
    private var failures = 0

    var counts: Counts {
        var c = Counts()
        for a in agents {
            switch a.status {
            case "input": c.input += 1
            case "waiting": c.waiting += 1
            case "working": c.working += 1
            case "failed": c.failed += 1
            default: break
            }
        }
        return c
    }

    /// Agents worth a dot: everything but idle ones, most urgent first (the stream's order).
    var active: [Agent] {
        agents.filter { ["input", "failed", "working", "waiting"].contains($0.status) }
    }

    func start() {
        launch()
    }

    func stop() {
        stopping = true
        process?.terminate()
    }

    private func launch() {
        guard !stopping else { return }
        guard let bin = Store.binary() else {
            problem = "agent-boards not found: run `make install`"
            retry(after: 10)
            return
        }
        let p = Process()
        p.executableURL = URL(fileURLWithPath: bin)
        p.arguments = ["stream", "--interval", "1000"]
        p.environment = Store.environment()
        let out = Pipe()
        p.standardOutput = out
        p.standardError = FileHandle.nullDevice
        out.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let data = handle.availableData
            if data.isEmpty {
                handle.readabilityHandler = nil
                return
            }
            DispatchQueue.main.async { self?.consume(data) }
        }
        p.terminationHandler = { [weak self] _ in
            DispatchQueue.main.async {
                guard let self, !self.stopping else { return }
                self.failures += 1
                self.problem = self.failures >= 2
                    ? "agent-boards has no stream: run make install"
                    : "agent-boards stopped, restarting"
                self.retry(after: self.failures >= 2 ? 10 : 3)
            }
        }
        do {
            try p.run()
            process = p
        } catch {
            problem = "could not start agent-boards"
            retry(after: 10)
        }
    }

    private func retry(after seconds: Double) {
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds) { [weak self] in
            self?.launch()
        }
    }

    private func consume(_ data: Data) {
        buffer.append(data)
        while let nl = buffer.firstIndex(of: 0x0A) {
            let line = buffer.subdata(in: buffer.startIndex..<nl)
            buffer.removeSubrange(buffer.startIndex...nl)
            if let snapshot = try? JSONDecoder().decode(StreamLine.self, from: line) {
                apply(snapshot.agents)
                if snapshot.update != update {
                    update = snapshot.update
                    if let u = update { announce(u) }
                }
                // One this notch doesn't know yet looks like the dashboard's own.
                let theme = Theme(rawValue: snapshot.theme ?? "") ?? .plain
                if theme != self.theme { self.theme = theme }
            }
        }
    }

    /// Takes a new snapshot; status changes worth knowing about become peeks.
    func apply(_ new: [Agent]) {
        if loaded {
            let old = Dictionary(agents.map { ($0.pid, $0) }, uniquingKeysWith: { a, _ in a })
            for a in new {
                guard let before = old[a.pid], before.status != a.status else { continue }
                switch a.status {
                case "input":
                    show(Peek(pid: a.pid, status: a.status, title: "\(a.title) needs you", detail: a.what, editor: a.editor))
                case "waiting" where before.status == "working":
                    show(Peek(pid: a.pid, status: a.status, title: "\(a.title) finished", detail: a.what, editor: a.editor))
                case "failed":
                    show(Peek(pid: a.pid, status: a.status, title: "\(a.title) failed", detail: a.what, editor: a.editor))
                default:
                    break
                }
            }
            // An alert the guard just raised: a risky command, a secret, a file outside.
            let fresh = new.flatMap { a in
                (a.findings ?? []).filter { $0.level == "alert" && !flagged.contains($0.id) }.map { (a, $0) }
            }
            if let (a, f) = fresh.first {
                let more = fresh.count > 1 ? " (+\(fresh.count - 1))" : ""
                show(Peek(pid: a.pid, status: "guard", title: "\(a.title): \(f.why ?? "flagged")\(more)", detail: f.what))
            }
        }
        for a in new {
            for f in a.findings ?? [] { flagged.insert(f.id) }
        }
        loaded = true
        problem = nil
        failures = 0
        agents = new
    }

    /// Says whether it showed.
    @discardableResult
    func show(_ p: Peek) -> Bool {
        // A reply being typed stays, and a request for input stays up over other news.
        if replying { return false }
        if let current = peek, current.status == "input", !current.note, p.status != "input" { return false }
        peek = p
        held = false
        answers = .none
        if p.hasActions && p.status == "input" && p.editor == nil { readPrompt(for: p) }
        schedule(after: p.hasActions ? (p.status == "input" ? 12 : 8) : p.url != nil ? 10 : 5)
        return true
    }

    /// Tells once about each newer version: a click on the line opens its release page.
    private func announce(_ u: Update) {
        let key = "toldUpdate"
        guard UserDefaults.standard.string(forKey: key) != u.version else { return }
        let p = Peek(pid: 0, status: "update", title: "agent-boards \(u.version) is out", detail: u.how, url: u.url)
        if show(p) { UserDefaults.standard.set(u.version, forKey: key) }
    }

    /// Opens a newer version's release page.
    func openRelease() {
        if let u = update, let url = URL(string: u.url) { NSWorkspace.shared.open(url) }
    }

    /// Takes the peek down after a while, unless the pointer is on it or a reply is typed.
    private func schedule(after seconds: Double) {
        peekEnd?.cancel()
        guard peek != nil, !held, !replying else { return }
        let end = DispatchWorkItem { [weak self] in self?.dismissPeek() }
        peekEnd = end
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: end)
    }

    /// The pointer is over the peek: it stays while the pointer does, and a bit after.
    func hold(_ on: Bool) {
        guard peek != nil, on != held else { return }
        held = on
        if on { peekEnd?.cancel() } else { schedule(after: 3) }
    }

    func dismissPeek() {
        peekEnd?.cancel()
        if replying { stopReply() }
        peek = nil
        held = false
        answers = .none
    }

    /// Brings the agent's terminal pane (WezTerm or tmux) to the front.
    func focus(pid: Int) {
        run(["focus", String(pid)])
    }

    /// Brings the dashboard's tab to the front, or starts the dashboard in a new tab.
    func openDashboard() {
        call(["focus"]) { [weak self] ok, out in
            if !ok {
                self?.show(Peek(pid: 0, status: "failed", title: "could not open the dashboard", detail: out))
            }
        }
    }

    // MARK: Actions on a peek

    @Published var answers: Answers = .none
    /// Something started from a peek is still running.
    @Published private(set) var busy = false
    @Published private(set) var replying = false
    @Published var reply = ""
    private var held = false
    /// Gives the notch the keyboard (to type a reply) or takes it back; set by the window.
    var keyboard: (Bool) -> Void = { _ in }

    /// Reads the choices off the screen of the agent that needs you.
    private func readPrompt(for p: Peek) {
        answers = .reading
        call(["answer", String(p.pid), "--json"]) { [weak self] ok, out in
            guard let self, self.peek?.id == p.id else { return }
            let prompt = ok ? try? JSONDecoder().decode(Prompt.self, from: Data(out.utf8)) : nil
            self.answers = prompt.map { .ready($0) } ?? .none
        }
    }

    /// Picks a choice in the agent's own prompt.
    func answer(_ choice: Prompt.Choice, for p: Peek) {
        busy = true
        call(["answer", String(p.pid), choice.key]) { [weak self] ok, out in
            guard let self else { return }
            self.busy = false
            self.dismissPeek()
            if ok {
                self.show(Peek(pid: p.pid, status: "working", title: "answered: \(choice.label)", detail: nil, note: true))
            } else {
                self.show(Peek(pid: p.pid, status: "failed", title: "couldn't answer", detail: out, note: true))
            }
        }
    }

    func startReply() {
        replying = true
        reply = ""
        peekEnd?.cancel()
        keyboard(true)
    }

    func stopReply() {
        guard replying else { return }
        replying = false
        reply = ""
        keyboard(false)
        schedule(after: 3)
    }

    /// Types the reply into the agent's terminal, as `agent-boards send` does.
    func sendReply(to p: Peek) {
        let text = reply.trimmingCharacters(in: .whitespacesAndNewlines)
        stopReply()
        guard !text.isEmpty else { return }
        type(text, to: p, saying: "sent")
    }

    /// After a failed turn: asks the agent to go on.
    func carryOn(_ p: Peek) {
        type("continue", to: p, saying: "asked to continue")
    }

    private func type(_ text: String, to p: Peek, saying done: String) {
        busy = true
        let project = agents.first { $0.pid == p.pid }?.title ?? "the agent"
        call(["send", String(p.pid), text]) { [weak self] ok, out in
            guard let self else { return }
            self.busy = false
            self.dismissPeek()
            if ok {
                self.show(Peek(pid: p.pid, status: "working", title: "\(done) \(project)", detail: text, note: true))
            } else {
                self.show(Peek(pid: p.pid, status: "failed", title: "couldn't send to \(project)", detail: out, note: true))
            }
        }
    }

    /// Runs agent-boards in the background; `done` gets on the main queue whether it worked,
    /// and what it printed (its error when it didn't).
    private func call(_ args: [String], done: @escaping (Bool, String) -> Void) {
        guard let bin = Store.binary() else {
            done(false, "agent-boards not found")
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            let p = Process()
            p.executableURL = URL(fileURLWithPath: bin)
            p.arguments = args
            p.environment = Store.environment()
            let out = Pipe()
            let err = Pipe()
            p.standardOutput = out
            p.standardError = err
            guard (try? p.run()) != nil else {
                DispatchQueue.main.async { done(false, "could not start agent-boards") }
                return
            }
            // Read both before waiting, so a full pipe can't stall it.
            var errData = Data()
            let group = DispatchGroup()
            group.enter()
            DispatchQueue.global().async {
                errData = err.fileHandleForReading.readDataToEndOfFile()
                group.leave()
            }
            let outData = out.fileHandleForReading.readDataToEndOfFile()
            group.wait()
            p.waitUntilExit()
            let ok = p.terminationStatus == 0
            let text = String(data: ok ? outData : errData, encoding: .utf8)?
                .trimmingCharacters(in: .whitespacesAndNewlines)
                .replacingOccurrences(of: "Error: ", with: "") ?? ""
            DispatchQueue.main.async { done(ok, text) }
        }
    }

    @Published private(set) var choices: Choices?
    @Published var kind: String?

    /// Loads the agents and folders to offer for a new session.
    func loadChoices() {
        guard let bin = Store.binary() else { return }
        DispatchQueue.global(qos: .userInitiated).async {
            let p = Process()
            p.executableURL = URL(fileURLWithPath: bin)
            p.arguments = ["new", "--list"]
            p.environment = Store.environment()
            let out = Pipe()
            p.standardOutput = out
            p.standardError = FileHandle.nullDevice
            guard (try? p.run()) != nil else { return }
            let data = out.fileHandleForReading.readDataToEndOfFile()
            p.waitUntilExit()
            let choices = try? JSONDecoder().decode(Choices.self, from: data)
            DispatchQueue.main.async {
                self.choices = choices
                if self.kind == nil || !(choices?.agents.contains { $0.kind == self.kind } ?? false) {
                    self.kind = choices?.agents.first?.kind
                }
            }
        }
    }

    /// Starts the chosen agent in a new terminal tab in `path`.
    func launch(in path: String) {
        guard let kind, let choice = choices?.agents.first(where: { $0.kind == kind }),
            let bin = Store.binary()
        else { return }
        let name = (path as NSString).lastPathComponent
        DispatchQueue.global(qos: .userInitiated).async {
            let p = Process()
            p.executableURL = URL(fileURLWithPath: bin)
            p.arguments = ["new", kind, path, "--command", choice.command]
            p.environment = Store.environment()
            let err = Pipe()
            p.standardOutput = FileHandle.nullDevice
            p.standardError = err
            let started = (try? p.run()) != nil
            let message = String(data: err.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8)?
                .trimmingCharacters(in: .whitespacesAndNewlines)
            p.waitUntilExit()
            DispatchQueue.main.async {
                if started && p.terminationStatus == 0 {
                    self.show(Peek(pid: 0, status: "working", title: "started \(choice.command)", detail: "in \(name)"))
                } else {
                    let why = message?.replacingOccurrences(of: "Error: ", with: "")
                    self.show(Peek(pid: 0, status: "failed", title: "could not start \(kind)", detail: why))
                }
            }
        }
    }

    private func run(_ args: [String]) {
        guard let bin = Store.binary() else { return }
        let p = Process()
        p.executableURL = URL(fileURLWithPath: bin)
        p.arguments = args
        p.environment = Store.environment()
        p.standardOutput = FileHandle.nullDevice
        p.standardError = FileHandle.nullDevice
        try? p.run()
    }

    /// Where agent-boards is: `AGENT_BOARDS_BIN`, the path set at build time, the usual
    /// install locations, then `PATH`. Apps opened from Finder get a short `PATH`, so it
    /// can't be the only place to look.
    static func binary() -> String? {
        let env = ProcessInfo.processInfo.environment
        let home = NSHomeDirectory()
        var candidates: [String] = []
        if let bin = env["AGENT_BOARDS_BIN"] { candidates.append(bin) }
        if let bin = Bundle.main.object(forInfoDictionaryKey: "AgentBoardsPath") as? String {
            candidates.append((bin as NSString).expandingTildeInPath)
        }
        candidates += [
            "\(home)/.cargo/bin/agent-boards", "/opt/homebrew/bin/agent-boards",
            "/usr/local/bin/agent-boards", "\(home)/.local/bin/agent-boards",
        ]
        for dir in (env["PATH"] ?? "").split(separator: ":") {
            candidates.append("\(dir)/agent-boards")
        }
        return candidates.first { FileManager.default.isExecutableFile(atPath: $0) }
    }

    /// The tools agent-boards calls (`wezterm`, `tmux`) live outside a Finder app's `PATH`.
    /// Started from a terminal, the app gets that terminal's environment (`open` passes it
    /// on) without running in it: the variables naming its pane go, so that new tabs open
    /// where you are rather than next to that pane (closed by now, maybe) and WezTerm comes
    /// to the front.
    static func environment() -> [String: String] {
        var env = ProcessInfo.processInfo.environment
        for name in ["WEZTERM_PANE", "WEZTERM_UNIX_SOCKET", "TMUX", "TMUX_PANE"] {
            env.removeValue(forKey: name)
        }
        let extra = [
            "/opt/homebrew/bin", "/usr/local/bin", "\(NSHomeDirectory())/.cargo/bin", "/usr/bin",
            "/bin", "/usr/sbin", "/sbin",
        ]
        env["PATH"] = ([env["PATH"]].compactMap { $0 } + extra).joined(separator: ":")
        return env
    }
}

// MARK: - Geometry

final class NotchState: ObservableObject {
    @Published var expanded = false {
        didSet {
            if !expanded && !picking { creating = false }
        }
    }
    /// Showing the "new agent" picker instead of the list.
    @Published var creating = false
    /// The Finder folder dialog is up: keep the picker when the notch closes meanwhile.
    var picking = false
    /// The camera housing (or, on screens without one, zero width and the menu bar's height).
    @Published var notch = CGSize(width: 0, height: 24)
}

enum Metrics {
    static let ear: CGFloat = 58
    static let shoulder: CGFloat = 8
    static let row: CGFloat = 32
    static let maxRows = 8
    static let width: CGFloat = 560
    static let window = CGSize(width: 680, height: 420)
    /// Dots in the left ear; more show as a count.
    static let dots = 4

    /// Ears only while something is going on; with every agent idle the notch stays as it is.
    static func collapsed(_ notch: CGSize, _ store: Store) -> CGSize {
        if store.active.isEmpty && store.problem == nil { return notch }
        return CGSize(width: notch.width + 2 * (ear + shoulder), height: notch.height)
    }

    static func peek(_ notch: CGSize, _ store: Store) -> CGSize {
        let ears = notch.width + 2 * (ear + shoulder)
        guard let p = store.peek, p.hasActions else {
            return CGSize(width: max(460, ears), height: notch.height + 40)
        }
        // The line, then the buttons; for a prompt, its question above its choices.
        var height = notch.height + 40 + 36
        if p.status == "input", !store.replying, case .ready(let prompt) = store.answers,
            prompt.question != nil
        {
            height += 20
        }
        return CGSize(width: max(width, ears), height: height)
    }

    static func expanded(_ notch: CGSize, rows: Int) -> CGSize {
        let shown = min(max(rows, 1), maxRows) + (rows > maxRows ? 1 : 0)
        return CGSize(
            width: max(width, notch.width + 2 * (ear + shoulder)),
            height: notch.height + CGFloat(shown) * row + 16)
    }

    /// Folders listed in the "new agent" picker.
    static let folders = 7

    /// The size the notch has right now.
    static func current(_ state: NotchState, _ store: Store) -> CGSize {
        if state.expanded && state.creating {
            let folders = min(store.choices?.folders.count ?? 0, Metrics.folders)
            // Agent chips, the folders, and "Choose folder…".
            return expanded(state.notch, rows: 2 + max(folders, 1))
        }
        if state.expanded { return expanded(state.notch, rows: store.agents.count) }
        if store.peek != nil { return peek(state.notch, store) }
        return collapsed(state.notch, store)
    }
}

/// Black like the camera housing: flat on top with small inward curves where it meets the
/// screen edge, rounded at the bottom.
struct NotchShape: Shape {
    var bottom: CGFloat
    var shoulder: CGFloat

    var animatableData: AnimatablePair<CGFloat, CGFloat> {
        get { AnimatablePair(bottom, shoulder) }
        set {
            bottom = newValue.first
            shoulder = newValue.second
        }
    }

    func path(in r: CGRect) -> Path {
        let s = shoulder
        let b = min(bottom, (r.height) / 2)
        var p = Path()
        p.move(to: CGPoint(x: r.minX, y: r.minY))
        p.addQuadCurve(to: CGPoint(x: r.minX + s, y: r.minY + s), control: CGPoint(x: r.minX + s, y: r.minY))
        p.addLine(to: CGPoint(x: r.minX + s, y: r.maxY - b))
        p.addQuadCurve(to: CGPoint(x: r.minX + s + b, y: r.maxY), control: CGPoint(x: r.minX + s, y: r.maxY))
        p.addLine(to: CGPoint(x: r.maxX - s - b, y: r.maxY))
        p.addQuadCurve(to: CGPoint(x: r.maxX - s, y: r.maxY - b), control: CGPoint(x: r.maxX - s, y: r.maxY))
        p.addLine(to: CGPoint(x: r.maxX - s, y: r.minY + s))
        p.addQuadCurve(to: CGPoint(x: r.maxX, y: r.minY), control: CGPoint(x: r.maxX - s, y: r.minY))
        p.closeSubpath()
        return p
    }
}

// MARK: - Views

struct NotchView: View {
    @ObservedObject var store: Store
    @ObservedObject var state: NotchState

    var body: some View {
        let size = Metrics.current(state, store)
        let roomy = state.expanded || store.peek?.hasActions == true
        let shape = NotchShape(bottom: roomy ? 22 : 11, shoulder: Metrics.shoulder)
        VStack(spacing: 0) {
            ZStack(alignment: .top) {
                shape.fill(Color.black)
                if state.expanded && store.theme != .plain {
                    Sky(theme: store.theme, top: state.notch.height)
                        .transition(.opacity)
                }
                Group {
                    if state.expanded {
                        Expanded(store: store, state: state)
                            .transition(.opacity)
                    } else {
                        VStack(spacing: 0) {
                            Collapsed(store: store, state: state)
                            if let peek = store.peek {
                                PeekView(peek: peek, store: store)
                                    .transition(.opacity)
                            }
                        }
                        .transition(.opacity)
                    }
                }
                .padding(.horizontal, Metrics.shoulder)
            }
            .frame(width: size.width, height: size.height)
            .clipShape(shape)
            .contextMenu {
                Button("Quit Agent Notch") { NSApp.terminate(nil) }
            }
            Spacer(minLength: 0)
        }
        .frame(width: Metrics.window.width, height: Metrics.window.height, alignment: .top)
        .animation(.spring(response: 0.38, dampingFraction: 0.82), value: size)
        .environment(\.colorScheme, .dark)
    }
}

/// The ears beside the camera: a dot per agent on the left, counts on the right.
struct Collapsed: View {
    @ObservedObject var store: Store
    @ObservedObject var state: NotchState

    var body: some View {
        HStack(spacing: 0) {
            Dots(agents: store.active, problem: store.problem)
                .frame(width: Metrics.ear, alignment: .leading)
            Color.clear.frame(width: state.notch.width)
            Tally(counts: store.counts, total: store.agents.count)
                .frame(width: Metrics.ear, alignment: .trailing)
        }
        .frame(height: state.notch.height)
        .opacity(store.active.isEmpty && store.problem == nil ? 0 : 1)
    }
}

struct Dots: View {
    let agents: [Agent]
    let problem: String?

    var body: some View {
        HStack(spacing: 4) {
            if problem != nil {
                Image(systemName: "exclamationmark.triangle.fill")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Palette.status("waiting"))
            } else {
                ForEach(Array(agents.prefix(Metrics.dots))) { a in
                    Mark(agent: a).frame(width: 10, height: 10)
                }
                if agents.count > Metrics.dots {
                    Text("+\(agents.count - Metrics.dots)")
                        .font(.system(size: 10, weight: .semibold, design: .rounded))
                        .foregroundStyle(Palette.dim)
                }
            }
        }
        .padding(.leading, 8)
    }
}

/// One agent as a dot: breathing while it thinks, a spinning ring while a tool runs,
/// blinking when it needs you. Animated by Core Animation, so the app itself stays idle.
struct Mark: NSViewRepresentable {
    let agent: Agent

    final class Coordinator {
        var key = ""
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeNSView(context: Context) -> NSView {
        let view = NSView(frame: NSRect(x: 0, y: 0, width: 10, height: 10))
        view.wantsLayer = true
        return view
    }

    func updateNSView(_ view: NSView, context: Context) {
        let key = "\(agent.status)-\(agent.doing ?? "")"
        guard key != context.coordinator.key, let root = view.layer else { return }
        context.coordinator.key = key
        root.sublayers?.forEach { $0.removeFromSuperlayer() }

        let dot = CAShapeLayer()
        let bounds = CGRect(x: 0, y: 0, width: 10, height: 10)
        dot.frame = bounds
        let color = NSColor(Palette.status(agent.status)).cgColor
        func circle(_ d: CGFloat) -> CGPath {
            CGPath(ellipseIn: CGRect(x: (10 - d) / 2, y: (10 - d) / 2, width: d, height: d), transform: nil)
        }
        func forever(_ path: String, from: Any, to: Any, duration: Double, reverse: Bool) -> CABasicAnimation {
            let a = CABasicAnimation(keyPath: path)
            a.fromValue = from
            a.toValue = to
            a.duration = duration
            a.autoreverses = reverse
            a.repeatCount = .infinity
            a.timingFunction = CAMediaTimingFunction(name: reverse ? .easeInEaseOut : .linear)
            return a
        }
        switch (agent.status, agent.doing) {
        case ("working", "tool"):
            dot.path = circle(8)
            dot.fillColor = nil
            dot.strokeColor = NSColor(Palette.tool).cgColor
            dot.lineWidth = 2
            dot.lineCap = .round
            dot.strokeEnd = 0.72
            dot.add(forever("transform.rotation.z", from: 0, to: -2 * Double.pi, duration: 0.9, reverse: false), forKey: "spin")
        case ("working", _):
            dot.path = circle(7)
            dot.fillColor = color
            dot.add(forever("transform.scale", from: 0.7, to: 1.1, duration: 0.7, reverse: true), forKey: "breathe")
            dot.add(forever("opacity", from: 0.6, to: 1.0, duration: 0.7, reverse: true), forKey: "glow")
        case ("input", _):
            dot.path = circle(8)
            dot.fillColor = color
            dot.add(forever("opacity", from: 1.0, to: 0.2, duration: 0.4, reverse: true), forKey: "blink")
        case ("waiting", _), ("failed", _):
            dot.path = circle(7)
            dot.fillColor = color
        default:
            dot.path = circle(5)
            dot.fillColor = color.copy(alpha: 0.55)
        }
        root.addSublayer(dot)
    }
}

/// The most urgent counts first: needs you, working, waiting.
struct Tally: View {
    let counts: Counts
    let total: Int

    var body: some View {
        let items: [(String, Int, Color)] = [
            ("exclamationmark.bubble.fill", counts.input, Palette.status("input")),
            ("xmark.octagon.fill", counts.failed, Palette.status("failed")),
            ("bolt.fill", counts.working, Palette.status("working")),
            ("checkmark.circle.fill", counts.waiting, Palette.status("waiting")),
        ].filter { $0.1 > 0 }
        HStack(spacing: 6) {
            if items.isEmpty {
                Label("\(total)", systemImage: "moon.zzz.fill")
                    .foregroundStyle(Palette.dim)
            }
            ForEach(Array(items.prefix(2).enumerated()), id: \.offset) { _, item in
                HStack(spacing: 2) {
                    Image(systemName: item.0)
                    Text("\(item.1)")
                }
                .foregroundStyle(item.2)
            }
        }
        .font(.system(size: 11, weight: .semibold, design: .rounded))
        .labelStyle(.titleAndIcon)
        .padding(.trailing, 8)
    }
}

struct PeekLine: View {
    let peek: Peek

    var body: some View {
        let symbol: String
        switch peek.status {
        case "input": symbol = "exclamationmark.bubble.fill"
        case "failed": symbol = "xmark.octagon.fill"
        case "guard": symbol = "exclamationmark.triangle.fill"
        case "working": symbol = "play.circle.fill"
        case "update": symbol = "arrow.down.circle.fill"
        default: symbol = "checkmark.circle.fill"
        }
        return HStack(spacing: 8) {
            Image(systemName: symbol)
                .foregroundStyle(Palette.status(peek.status))
            Text(peek.title)
                .font(.system(size: 12.5, weight: .semibold))
                .foregroundStyle(.white)
                .lineLimit(1)
            if let detail = peek.detail {
                Text(detail)
                    .font(.system(size: 12))
                    .foregroundStyle(Palette.muted)
                    .lineLimit(1)
                    .truncationMode(.tail)
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 16)
        .frame(height: 40)
        .contentShape(Rectangle())
    }
}

/// A peek: its line (a click opens the agent), then what can be done about it from here.
struct PeekView: View {
    let peek: Peek
    @ObservedObject var store: Store

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            PeekLine(peek: peek)
                .onTapGesture {
                    if let link = peek.url, let url = URL(string: link) {
                        NSWorkspace.shared.open(url)
                    } else if peek.pid != 0 {
                        store.focus(pid: peek.pid)
                    }
                    store.dismissPeek()
                }
            if peek.hasActions {
                PeekActions(peek: peek, store: store)
                    .padding(.horizontal, 14)
                    .padding(.bottom, 10)
            }
        }
    }
}

/// Needs you: the choices of its prompt. Finished: reply. Failed: continue. Always: open.
struct PeekActions: View {
    let peek: Peek
    @ObservedObject var store: Store
    @FocusState private var typing: Bool

    var body: some View {
        Group {
            if store.replying {
                replyField
            } else if let editor = peek.editor, peek.status != "guard" {
                // Its prompts and replies are in the editor.
                HStack(spacing: 8) {
                    Text(peek.status == "input" ? "Answer it in \(editor)" : "Reply to it in \(editor)")
                        .font(.system(size: 12))
                        .foregroundStyle(Palette.muted)
                        .lineLimit(1)
                    Spacer(minLength: 0)
                    open
                }
            } else if peek.status == "input" {
                choices
            } else if peek.status == "guard" {
                HStack(spacing: 6) {
                    open
                    Spacer(minLength: 0)
                    ActionButton(title: nil, symbol: "xmark", tint: Palette.muted) { store.dismissPeek() }
                        .help("Dismiss; `!` in agent-boards lists everything the guard flagged")
                }
            } else {
                HStack(spacing: 6) {
                    if peek.status == "waiting" {
                        ActionButton(title: "Reply…", symbol: "arrowshape.turn.up.left.fill", tint: Palette.status("working")) {
                            store.startReply()
                        }
                    } else {
                        ActionButton(title: "Continue", symbol: "arrow.clockwise", tint: Palette.status("waiting")) {
                            store.carryOn(peek)
                        }
                        .help("Types “continue” into its terminal")
                    }
                    open
                    Spacer(minLength: 0)
                }
            }
        }
        .disabled(store.busy)
        .opacity(store.busy ? 0.5 : 1)
    }

    private var open: some View {
        ActionButton(title: "Open", symbol: "macwindow", tint: Palette.muted) {
            store.focus(pid: peek.pid)
            store.dismissPeek()
        }
        .help(peek.editor.map { "Open its session in \($0)" } ?? "Bring its terminal to the front")
    }

    @ViewBuilder private var choices: some View {
        switch store.answers {
        case .ready(let prompt):
            VStack(alignment: .leading, spacing: 6) {
                if let question = prompt.question {
                    Text(question)
                        .font(.system(size: 12))
                        .foregroundStyle(Color.white.opacity(0.85))
                        .lineLimit(1)
                        .truncationMode(.tail)
                        .frame(height: 14)
                }
                HStack(spacing: 6) {
                    ForEach(prompt.choices.prefix(4)) { c in
                        ChoiceChip(choice: c) { store.answer(c, for: peek) }
                    }
                    Spacer(minLength: 0)
                    open
                }
            }
        case .reading:
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text("reading its prompt…")
                    .font(.system(size: 12))
                    .foregroundStyle(Palette.muted)
                Spacer(minLength: 0)
                open
            }
        case .none:
            HStack(spacing: 8) {
                Text("No choices on its screen: answer it in its terminal")
                    .font(.system(size: 12))
                    .foregroundStyle(Palette.muted)
                    .lineLimit(1)
                Spacer(minLength: 0)
                open
            }
        }
    }

    private var replyField: some View {
        HStack(spacing: 6) {
            TextField("Reply…", text: $store.reply)
                .textFieldStyle(.plain)
                .font(.system(size: 12.5))
                .foregroundStyle(.white)
                .padding(.horizontal, 10)
                .frame(height: 26)
                .background(Color.white.opacity(0.09), in: RoundedRectangle(cornerRadius: 7))
                .focused($typing)
                .onSubmit { store.sendReply(to: peek) }
                .onExitCommand { store.stopReply() }
                .onAppear {
                    // Once the window has the keyboard.
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) { typing = true }
                }
            ActionButton(title: "Send", symbol: "paperplane.fill", tint: Palette.status("working")) {
                store.sendReply(to: peek)
            }
            ActionButton(title: nil, symbol: "xmark", tint: Palette.muted) { store.stopReply() }
                .help("Cancel (esc)")
        }
    }
}

struct ActionButton: View {
    let title: String?
    let symbol: String
    let tint: Color
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 5) {
                Image(systemName: symbol)
                    .font(.system(size: 10.5, weight: .semibold))
                if let title {
                    Text(title)
                        .font(.system(size: 11.5, weight: .semibold))
                        .lineLimit(1)
                }
            }
            .padding(.horizontal, 9)
            .frame(height: 24)
            .background(tint.opacity(0.16), in: Capsule())
            .foregroundStyle(tint)
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
    }
}

/// One choice of an agent's prompt: its number and (shortened) label.
struct ChoiceChip: View {
    let choice: Prompt.Choice
    let action: () -> Void

    var body: some View {
        let label = choice.label.count > 24 ? String(choice.label.prefix(23)) + "…" : choice.label
        Button(action: action) {
            HStack(spacing: 5) {
                Text(choice.key)
                    .font(.system(size: 10.5, weight: .bold, design: .rounded))
                    .foregroundStyle(Color.black)
                    .frame(width: 16, height: 16)
                    .background(Palette.status("input"), in: Circle())
                Text(label)
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(.white)
                    .lineLimit(1)
                    .truncationMode(.tail)
            }
            .padding(.leading, 4)
            .padding(.trailing, 9)
            .frame(height: 24)
            .background(Color.white.opacity(choice.selected ? 0.18 : 0.09), in: Capsule())
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .help(choice.label)
    }
}

struct Expanded: View {
    @ObservedObject var store: Store
    @ObservedObject var state: NotchState

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 0) {
                HStack(spacing: 8) {
                    if state.creating {
                        Button {
                            state.creating = false
                        } label: {
                            Image(systemName: "chevron.left")
                        }
                        .buttonStyle(.plain)
                        .foregroundStyle(Palette.muted)
                        Text("new agent")
                            .foregroundStyle(.white)
                    } else {
                        // A click on the title brings up the dashboard.
                        HStack(spacing: 8) {
                            Image(systemName: store.theme.symbol)
                                .foregroundStyle(store.theme.color)
                            Text("agents")
                                .foregroundStyle(.white)
                        }
                        .contentShape(Rectangle())
                        .onTapGesture {
                            store.openDashboard()
                            state.expanded = false
                        }
                        .help("Open the agent-boards dashboard")
                        Button {
                            store.loadChoices()
                            state.creating = true
                        } label: {
                            Image(systemName: "plus.circle.fill")
                                .font(.system(size: 14))
                        }
                        .buttonStyle(.plain)
                        .foregroundStyle(Palette.status("working"))
                        .help("Start an agent in a new terminal tab")
                        if let u = store.update {
                            // A newer version: its release page, and how to get it.
                            Button {
                                store.openRelease()
                                state.expanded = false
                            } label: {
                                Text("↑ \(u.version)")
                                    .font(.system(size: 11, weight: .semibold, design: .rounded))
                            }
                            .buttonStyle(.plain)
                            .foregroundStyle(Palette.status("update"))
                            .help("agent-boards \(u.version) is out: \(u.how)")
                        }
                    }
                }
                .font(.system(size: 12, weight: .semibold))
                .frame(maxWidth: .infinity, alignment: .leading)
                Color.clear.frame(width: state.notch.width)
                Group {
                    if state.creating {
                        // What will run in the new tab.
                        Text(store.choices?.agents.first { $0.kind == store.kind }?.command ?? "")
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(Palette.muted)
                            .lineLimit(1)
                            .padding(.trailing, 10)
                    } else {
                        Tally(counts: store.counts, total: store.agents.count)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .trailing)
            }
            .padding(.leading, 12)
            .frame(height: state.notch.height)

            if state.creating {
                NewAgent(store: store, state: state)
            } else if let problem = store.problem {
                Text(problem)
                    .font(.system(size: 12))
                    .foregroundStyle(Palette.muted)
                    .frame(height: Metrics.row)
            } else if store.agents.isEmpty {
                Text("No agents running")
                    .font(.system(size: 12))
                    .foregroundStyle(Palette.muted)
                    .frame(height: Metrics.row)
            } else {
                VStack(spacing: 0) {
                    ForEach(store.agents.prefix(Metrics.maxRows)) { a in
                        Row(agent: a)
                            .onTapGesture {
                                store.focus(pid: a.pid)
                                state.expanded = false
                            }
                    }
                    if store.agents.count > Metrics.maxRows {
                        Text("+\(store.agents.count - Metrics.maxRows) more")
                            .font(.system(size: 11))
                            .foregroundStyle(Palette.dim)
                            .frame(height: Metrics.row)
                    }
                }
                .padding(.horizontal, 6)
            }
            Spacer(minLength: 0)
        }
    }
}

/// What the theme has drift through the open notch, behind the list, and the lights along its
/// lower edge. Drawn from the clock, as the dashboard draws them: where each one is follows
/// from the time, so nothing is kept between frames. Still when the system asks for less motion.
struct Sky: View {
    let theme: Theme
    /// Where the list starts, below the title row.
    let top: CGFloat

    var body: some View {
        let still = NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        TimelineView(.animation(minimumInterval: 1.0 / 30, paused: still)) { timeline in
            Canvas { ctx, size in
                paint(ctx, size: size, t: timeline.date.timeIntervalSinceReferenceDate)
            }
        }
        .allowsHitTesting(false)
    }

    /// The frame at time `t`, in seconds.
    func paint(_ ctx: GraphicsContext, size: CGSize, t: Double) {
        // Below the title row and right of the status icons, where a glyph could pass for a
        // status: it falls (or rises) behind the names only.
        let left = Metrics.shoulder + 44
        let area = CGRect(x: left, y: top, width: size.width - left - Metrics.shoulder, height: size.height - top)
        if let d = theme.drift, area.width > 0, area.height > 0 {
            var clipped = ctx
            clipped.clip(to: Path(area))
            drift(d, in: clipped, area: area, t: t)
        }
        lights(in: ctx, size: size, t: t)
    }

    private func drift(_ d: Theme.Drift, in ctx: GraphicsContext, area: CGRect, t: Double) {
        // All in Double: mixing in CGFloat leaves some compilers two `sin`s to choose from.
        let (minX, minY) = (Double(area.minX), Double(area.minY))
        let (width, height) = (Double(area.width), Double(area.height))
        let span = height + 24
        // Each glyph in each color is laid out once a frame, however many show it.
        var laid: [Int: GraphicsContext.ResolvedText] = [:]
        for i in 0..<d.count {
            // Its own column, pace, start, glyph, color and size, the same every frame.
            let h = Sky.hash(UInt64(i) &* 7919 &+ 104_729)
            let column = minX + (Double(i) + Double(h % 1000) / 1000) / Double(d.count) * width
            let pace = 0.6 + Double((h >> 10) % 80) / 100
            let phase = Double((h >> 20) % 1000) / 1000 * span
            let travelled = (phase + t * abs(d.speed) * pace).truncatingRemainder(dividingBy: span)
            let down = d.speed >= 0 ? travelled - 12 : span - 12 - travelled
            let sway: Double = sin(t * 0.9 + phase) * d.sway
            let x = column + sway
            let g = Int((h >> 30) % UInt64(d.glyphs.count))
            let c = Int((h >> 40) % UInt64(d.colors.count))
            let key = g * d.colors.count + c
            let text: GraphicsContext.ResolvedText
            if let known = laid[key] {
                text = known
            } else {
                text = ctx.resolve(Text(d.glyphs[g]).font(.system(size: 10)).foregroundColor(d.colors[c]))
                laid[key] = text
            }
            // Fainter toward the edge they leave by.
            let through = max(0, min(1, down / height))
            let fade = d.speed >= 0 ? through : 1 - through
            var one = ctx
            one.opacity = 0.42 * (1 - fade * 0.6)
            one.translateBy(x: CGFloat(x), y: CGFloat(minY + down))
            let scale = 0.8 + Double((h >> 50) % 50) / 100
            one.scaleBy(x: CGFloat(scale), y: CGFloat(scale))
            one.draw(text, at: .zero)
        }
    }

    /// Inside the rounded corners, in the empty band below the list, each light twinkling at its
    /// own pace.
    private func lights(in ctx: GraphicsContext, size: CGSize, t: Double) {
        let (colors, lanterns) = theme.lights
        let inset = Double(Metrics.shoulder) + 24
        let across = Double(size.width) - 2 * inset
        guard !colors.isEmpty, across > 0 else { return }
        let y = Double(size.height) - 7
        let n = max(2, Int(across / 18))
        let step = across / Double(n - 1)
        for i in 0..<n {
            let x = inset + Double(i) * step
            let period = 1.6 + Double(i % 5) * 0.3
            let twinkle: Double = 0.5 + 0.5 * sin(2 * Double.pi * t / period + Double(i) * 0.77)
            let color = colors[i % colors.count]
            let glow = CGRect(x: x - 5, y: y - 5, width: 10, height: 10)
            ctx.fill(Path(ellipseIn: glow), with: .color(color.opacity(0.2 * twinkle)))
            var bulb = Path()
            if lanterns {
                let r = 2.8
                bulb.move(to: CGPoint(x: x, y: y - r))
                bulb.addLine(to: CGPoint(x: x + r, y: y))
                bulb.addLine(to: CGPoint(x: x, y: y + r))
                bulb.addLine(to: CGPoint(x: x - r, y: y))
                bulb.closeSubpath()
            } else {
                bulb.addEllipse(in: CGRect(x: x - 2.2, y: y - 2.2, width: 4.4, height: 4.4))
            }
            ctx.fill(bulb, with: .color(color.opacity(0.35 + 0.65 * twinkle)))
        }
    }

    /// A well-mixed number from a seed: the same seed, the same number.
    private static func hash(_ seed: UInt64) -> UInt64 {
        var x = seed &+ 0x9e37_79b9_7f4a_7c15
        x = (x ^ (x >> 30)) &* 0xbf58_476d_1ce4_e5b9
        x = (x ^ (x >> 27)) &* 0x94d0_49bb_1331_11eb
        return x ^ (x >> 31)
    }
}

/// One agent: what it is, what it is doing, for how long. A click jumps to its terminal.
struct Row: View {
    let agent: Agent

    var body: some View {
        HStack(spacing: 9) {
            StatusIcon(agent: agent)
                .frame(width: 18)
            Text(agent.title)
                .font(.system(size: 12.5, weight: .semibold))
                .foregroundStyle(.white)
                .lineLimit(1)
                .layoutPriority(1)
            Text(agent.kind)
                .font(.system(size: 10.5, weight: .medium))
                .foregroundStyle(Palette.provider(agent.kind))
            if let f = agent.findings, !f.isEmpty {
                // What the guard flagged: red with an alert among them, else yellow.
                HStack(spacing: 2) {
                    Image(systemName: "exclamationmark.triangle.fill")
                    Text("\(f.count)")
                }
                .font(.system(size: 10.5, weight: .semibold))
                .foregroundStyle(Palette.status(f.contains { $0.level == "alert" } ? "failed" : "waiting"))
                .help(f.first?.why ?? "")
            }
            Spacer(minLength: 8)
            Doing(agent: agent)
                .lineLimit(1)
                .truncationMode(.tail)
            if agent.subagents > 0 {
                HStack(spacing: 2) {
                    Image(systemName: "arrow.triangle.branch")
                    Text("\(agent.subagents)")
                }
                .font(.system(size: 10.5, weight: .semibold))
                .foregroundStyle(Palette.provider(agent.kind))
            }
            Text(elapsed(since: agent.since) ?? "")
                .font(.system(size: 11, design: .rounded))
                .monospacedDigit()
                .foregroundStyle(Palette.dim)
                .frame(minWidth: 34, alignment: .trailing)
        }
        .padding(.horizontal, 10)
        .frame(height: Metrics.row)
        .contentShape(Rectangle())
    }
}

struct StatusIcon: View {
    let agent: Agent

    var body: some View {
        let color = agent.doing == "tool" ? Palette.tool : Palette.status(agent.status)
        Image(systemName: Symbols.status(agent))
            .font(.system(size: 12.5, weight: .semibold))
            .foregroundStyle(color)
            .modifier(Pulse(active: agent.status == "working" || agent.status == "input"))
    }
}

struct Pulse: ViewModifier {
    let active: Bool

    func body(content: Content) -> some View {
        if #available(macOS 14.0, *) {
            content.symbolEffect(.pulse, options: .repeating, isActive: active)
        } else {
            content
        }
    }
}

/// Thinking (with dots that fill in), the tool and its argument, or what it waits on.
struct Doing: View {
    let agent: Agent

    var body: some View {
        switch (agent.status, agent.doing) {
        case ("working", "thinking"):
            TimelineView(.periodic(from: .now, by: 0.4)) { context in
                let n = Int(context.date.timeIntervalSinceReferenceDate / 0.4) % 4
                Text("thinking" + String(repeating: ".", count: n))
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(Palette.status("working"))
                    .frame(width: 74, alignment: .leading)
            }
        case ("working", "tool"):
            HStack(spacing: 5) {
                Text(agent.tool ?? "tool")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Palette.tool)
                if let what = agent.what {
                    Text(what)
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(Palette.muted)
                }
            }
        case ("input", _):
            Text(agent.what ?? "needs you")
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(Palette.status("input"))
        case ("failed", _):
            Text(agent.what ?? "failed")
                .font(.system(size: 12))
                .foregroundStyle(Palette.status("failed"))
        default:
            Text(agent.what ?? agent.status)
                .font(.system(size: 12))
                .foregroundStyle(agent.status == "waiting" ? Palette.muted : Palette.dim)
        }
    }
}

// MARK: - New agent

/// Pick an agent, then a folder (a recent one, or any via Finder): it starts in a new tab.
struct NewAgent: View {
    @ObservedObject var store: Store
    @ObservedObject var state: NotchState

    var body: some View {
        VStack(spacing: 0) {
            if let choices = store.choices {
                // The agents, as chips.
                HStack(spacing: 6) {
                    ForEach(choices.agents) { c in
                        let on = store.kind == c.kind
                        Text(c.kind)
                            .font(.system(size: 11.5, weight: .semibold))
                            .fixedSize()
                            .padding(.horizontal, 9)
                            .padding(.vertical, 3)
                            .background(on ? Palette.provider(c.kind) : Color.white.opacity(0.07), in: Capsule())
                            .foregroundStyle(on ? Color.black : Palette.provider(c.kind))
                            .onTapGesture { store.kind = c.kind }
                    }
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, 12)
                .frame(height: Metrics.row)

                ForEach(choices.folders.prefix(Metrics.folders)) { f in
                    FolderRow(folder: f)
                        .onTapGesture {
                            store.launch(in: f.path)
                            state.expanded = false
                        }
                }
                FolderRow(folder: nil)
                    .onTapGesture { choose() }
            } else {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("reading recent folders…")
                        .font(.system(size: 12))
                        .foregroundStyle(Palette.muted)
                }
                .frame(height: Metrics.row)
            }
        }
        .padding(.horizontal, 6)
    }

    /// Any folder, from a Finder dialog.
    private func choose() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.prompt = "Start \(store.kind ?? "agent") here"
        panel.directoryURL = URL(fileURLWithPath: NSHomeDirectory())
        state.picking = true
        NSApp.activate(ignoringOtherApps: true)
        panel.begin { response in
            state.picking = false
            state.creating = false
            if response == .OK, let url = panel.url {
                store.launch(in: url.path)
            }
        }
    }
}

struct FolderRow: View {
    /// `nil` for "Choose folder…".
    let folder: Choices.Folder?

    var body: some View {
        HStack(spacing: 9) {
            Image(systemName: folder == nil ? "folder.badge.plus" : "folder.fill")
                .font(.system(size: 12))
                .foregroundStyle(folder?.running == true ? Palette.status("working") : Palette.muted)
                .frame(width: 18)
            if let f = folder {
                Text(f.name)
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(.white)
                    .lineLimit(1)
                    .layoutPriority(1)
                Text(f.parent)
                    .font(.system(size: 11))
                    .foregroundStyle(Palette.dim)
                    .lineLimit(1)
                    .truncationMode(.head)
                Spacer(minLength: 8)
                ForEach(f.agents.prefix(3), id: \.self) { k in
                    Text(k)
                        .font(.system(size: 10.5, weight: .medium))
                        .foregroundStyle(Palette.provider(k))
                }
                Text(f.running ? "running" : FolderRow.ago(f.last))
                    .font(.system(size: 11, design: .rounded))
                    .foregroundStyle(Palette.dim)
                    .frame(minWidth: 44, alignment: .trailing)
            } else {
                Text("Choose folder…")
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(Palette.muted)
                Spacer(minLength: 0)
            }
        }
        .padding(.horizontal, 10)
        .frame(height: Metrics.row)
        .contentShape(Rectangle())
    }

    static func ago(_ iso: String?) -> String {
        guard let iso else { return "" }
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let date = f.date(from: iso) ?? ISO8601DateFormatter().date(from: iso)
        guard let date else { return "" }
        return elapsed(since: Int(date.timeIntervalSince1970)) ?? ""
    }
}

// MARK: - Window

final class NotchPanel: NSPanel {
    /// Only while a reply is typed: the panel never takes the keyboard otherwise, and as a
    /// non-activating panel it doesn't take the app in front away even then.
    var typing = false
    override var canBecomeKey: Bool { typing }
    override var canBecomeMain: Bool { false }
}

/// Clicks land on the first try, without activating the app.
final class HostingView<Content: View>: NSHostingView<Content> {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}

final class NotchController: NSObject, NSApplicationDelegate {
    let store = Store()
    let state = NotchState()
    private var panel: NotchPanel?
    private var screen: NSScreen?
    private var timer: Timer?
    private var leftAt: Date?
    private var enteredAt: Date?
    /// The app that had the keyboard before a reply was typed.
    private var previous: NSRunningApplication?

    func applicationDidFinishLaunching(_ notification: Notification) {
        let panel = NotchPanel(
            contentRect: NSRect(origin: .zero, size: Metrics.window),
            styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = false
        // Above the menu bar, on every Space, over full-screen apps too.
        panel.level = NSWindow.Level(rawValue: NSWindow.Level.mainMenu.rawValue + 3)
        panel.collectionBehavior = [.canJoinAllSpaces, .stationary, .fullScreenAuxiliary, .ignoresCycle]
        panel.isMovable = false
        panel.ignoresMouseEvents = true
        let host = HostingView(rootView: NotchView(store: store, state: state))
        host.frame = NSRect(origin: .zero, size: Metrics.window)
        panel.contentView = host
        self.panel = panel
        place()
        panel.orderFrontRegardless()

        store.keyboard = { [weak self] on in self?.keyboard(on) }
        store.start()
        // The panel lets clicks through except over the notch itself, so it can't rely on
        // its own mouse events to notice the pointer: poll where it is instead.
        timer = Timer.scheduledTimer(withTimeInterval: 1.0 / 20, repeats: true) { [weak self] _ in
            self?.track()
        }
        NotificationCenter.default.addObserver(
            self, selector: #selector(screensChanged),
            name: NSApplication.didChangeScreenParametersNotification, object: nil)
    }

    func applicationWillTerminate(_ notification: Notification) {
        store.stop()
    }

    @objc private func screensChanged() {
        place()
    }

    /// Lets the notch take typing for a reply, then gives it back to the app that had it.
    private func keyboard(_ on: Bool) {
        guard let panel else { return }
        if on {
            previous = NSWorkspace.shared.frontmostApplication
            panel.typing = true
            panel.ignoresMouseEvents = false
            panel.makeKey()
        } else {
            panel.typing = false
            if let app = previous, app != NSRunningApplication.current {
                app.activate(options: [])
            }
            previous = nil
        }
    }

    /// On the screen with a camera housing if there is one, else the main screen.
    private func place() {
        guard let panel else { return }
        let target = NSScreen.screens.first { $0.safeAreaInsets.top > 0 } ?? NSScreen.main
        guard let screen = target else { return }
        self.screen = screen
        let f = screen.frame
        if screen.safeAreaInsets.top > 0, let l = screen.auxiliaryTopLeftArea,
            let r = screen.auxiliaryTopRightArea
        {
            state.notch = CGSize(width: f.width - l.width - r.width, height: screen.safeAreaInsets.top)
        } else {
            let bar = f.maxY - screen.visibleFrame.maxY
            state.notch = CGSize(width: 0, height: bar > 0 ? bar : 24)
        }
        let w = Metrics.window
        panel.setFrame(NSRect(x: f.midX - w.width / 2, y: f.maxY - w.height, width: w.width, height: w.height), display: true)
    }

    private func track() {
        guard let screen, let panel else { return }
        let size = Metrics.current(state, store)
        let f = screen.frame
        let hot = NSRect(x: f.midX - size.width / 2, y: f.maxY - size.height, width: size.width, height: size.height)
            .insetBy(dx: -2, dy: -2)
        let inside = hot.contains(NSEvent.mouseLocation)
        if panel.ignoresMouseEvents == inside {
            panel.ignoresMouseEvents = !inside
        }
        let now = Date()
        if inside {
            leftAt = nil
            // Over a peek with buttons: it stays up for them instead of the list opening.
            if !state.expanded, let peek = store.peek, peek.hasActions || store.replying {
                store.hold(true)
                enteredAt = nil
                return
            }
            // Open after a short rest, so passing through the menu bar doesn't.
            let since = enteredAt ?? now
            enteredAt = since
            if !state.expanded && now.timeIntervalSince(since) > 0.15 {
                state.expanded = true
                store.dismissPeek()
            }
        } else {
            enteredAt = nil
            store.hold(false)
            guard state.expanded else { return }
            if let t = leftAt {
                if now.timeIntervalSince(t) > 0.25 {
                    state.expanded = false
                    leftAt = nil
                }
            } else {
                leftAt = now
            }
        }
    }
}

// MARK: - Snapshots

/// `AgentNotch --snapshot DIR`: waits for the first data from agent-boards, then writes what
/// the notch looks like collapsed, peeking and open as PNGs, without showing a window.
@MainActor
func snapshot(to dir: String) {
    let store = Store()
    store.start()
    let deadline = Date().addingTimeInterval(15)
    while store.agents.isEmpty && store.problem == nil && Date() < deadline {
        RunLoop.main.run(until: Date().addingTimeInterval(0.1))
    }
    let state = NotchState()
    let screen = NSScreen.screens.first { $0.safeAreaInsets.top > 0 }
    if let s = screen, let l = s.auxiliaryTopLeftArea, let r = s.auxiliaryTopRightArea {
        state.notch = CGSize(width: s.frame.width - l.width - r.width, height: s.safeAreaInsets.top)
    } else {
        state.notch = CGSize(width: 200, height: 38)
    }
    try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
    func render(_ name: String) {
        let size = Metrics.current(state, store)
        let view = NotchView(store: store, state: state)
            .frame(width: Metrics.window.width, height: size.height + 24, alignment: .top)
            .background(Color(white: 0.18))
        let renderer = ImageRenderer(content: view)
        renderer.scale = 2
        guard let image = renderer.nsImage, let tiff = image.tiffRepresentation,
            let rep = NSBitmapImageRep(data: tiff), let png = rep.representation(using: .png, properties: [:])
        else { return }
        try? png.write(to: URL(fileURLWithPath: "\(dir)/\(name).png"))
        print("\(dir)/\(name).png")
    }
    render("collapsed")
    if let a = store.agents.first {
        store.show(Peek(pid: a.pid, status: "waiting", title: "\(a.title) finished", detail: a.what))
        render("peek")
        store.dismissPeek()
        // What the buttons look like: a prompt's choices, then a reply being typed.
        store.show(Peek(pid: a.pid, status: "input", title: "\(a.title) needs you", detail: "Bash: git push origin main"))
        store.answers = .ready(Prompt(question: "Do you want to proceed?", choices: [
            Prompt.Choice(key: "1", label: "Yes", selected: true),
            Prompt.Choice(key: "2", label: "Yes, and don't ask again for git push commands", selected: false),
            Prompt.Choice(key: "3", label: "No, and tell Claude what to do differently (esc)", selected: false),
        ]))
        render("peek-input")
        store.dismissPeek()
        store.show(Peek(pid: a.pid, status: "failed", title: "\(a.title) failed", detail: "API Error: 529 overloaded"))
        render("peek-failed")
        store.dismissPeek()
        store.show(Peek(pid: a.pid, status: "guard", title: "\(a.title): force push to main", detail: "git push --force origin main"))
        render("peek-guard")
        store.dismissPeek()
        store.show(Peek(pid: a.pid, status: "waiting", title: "\(a.title) finished", detail: a.what))
        store.startReply()
        store.reply = "run the tests again"
        render("peek-reply")
        store.stopReply()
        store.dismissPeek()
    }
    state.expanded = true
    render("expanded")
    store.loadChoices()
    let until = Date().addingTimeInterval(10)
    while store.choices == nil && Date() < until {
        RunLoop.main.run(until: Date().addingTimeInterval(0.1))
    }
    state.creating = true
    render("new")
    store.stop()
}

// MARK: - Main

let args = CommandLine.arguments
if let i = args.firstIndex(of: "--snapshot"), i + 1 < args.count {
    MainActor.assumeIsolated { snapshot(to: args[i + 1]) }
} else {
    let app = NSApplication.shared
    let controller = NotchController()
    app.delegate = controller
    app.setActivationPolicy(.accessory)
    app.run()
}
