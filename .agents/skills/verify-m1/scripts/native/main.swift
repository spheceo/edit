// A JSON-lines driver for a single native Edit verification window.
import AppKit
import ApplicationServices
import AVFoundation
import ScreenCaptureKit
import SystemConfiguration

struct Failure: LocalizedError {
    let message: String
    var errorDescription: String? { message }
    init(_ message: String) { self.message = message }
}

func require(_ condition: Bool, _ message: String) throws {
    if !condition { throw Failure(message) }
}

func verificationConsole() throws {
    var uid: uid_t = 0
    let user = SCDynamicStoreCopyConsoleUser(nil, &uid, nil) as String?
    try require(user == "editverify" && uid == getuid() && uid != 0,
                "Run as editverify in its active Mac console session")
    let session = CGSessionCopyCurrentDictionary() as? [String: Any]
    try require(session?["kCGSessionOnConsoleKey"] as? Bool == true &&
                session?["kCGSessionUserIDKey"] as? UInt32 == uid &&
                session?["CGSSessionScreenIsLocked"] as? Bool != true,
                "Verification console must be active and unlocked")
}

func processArguments(_ pid: pid_t) throws -> ([String], [String]) {
    var mib = [CTL_KERN, KERN_PROCARGS2, pid]
    var size = Int(sysconf(_SC_ARG_MAX))
    try require(size > MemoryLayout<Int32>.size, "Cannot determine argument buffer size")
    var bytes = [UInt8](repeating: 0, count: size)
    let status = bytes.withUnsafeMutableBytes { buffer in
        sysctl(&mib, 3, buffer.baseAddress, &size, nil, 0)
    }
    try require(status == 0 && size > 4, "Cannot read target arguments")
    let count = bytes.withUnsafeBytes { Int($0.loadUnaligned(as: Int32.self)) }
    let fields = bytes[4..<size].split(separator: 0).map { String(decoding: $0, as: UTF8.self) }
    try require(count > 0 && fields.count > count, "Invalid target arguments")
    return (Array(fields[1...count]), Array(fields.dropFirst(count + 1)))
}

struct Command: Decodable {
    let op: String
    let x: Double?
    let y: Double?
    let text: String?
    let key: String?
    let modifiers: [String]?
    let path: String?
}

@MainActor
final class Driver {
    let pid: pid_t
    let executable: String
    let windowID: CGWindowID
    let launched: Date
    var recording: (SCStream, SCRecordingOutput)?

    init(pid: pid_t, executable: String, windowID: CGWindowID) throws {
        try verificationConsole()
        self.pid = pid
        self.executable = URL(fileURLWithPath: executable).resolvingSymlinksInPath().path
        try require(URL(fileURLWithPath: self.executable).lastPathComponent == "edit-window",
                    "Target executable must be a native edit-window build")
        self.windowID = windowID
        guard let launched = NSRunningApplication(processIdentifier: pid)?.launchDate else {
            throw Failure("Target has no application launch date")
        }
        self.launched = launched
        _ = try verify()
    }

    func verify(input: Bool = false) throws -> CGRect {
        try verificationConsole()
        let app = NSRunningApplication(processIdentifier: pid)
        try require(app?.launchDate == launched &&
                    app?.executableURL?.resolvingSymlinksInPath().path == executable,
                    "Target application changed")
        let home = NSHomeDirectory() + "/.edit-verify"
        let (args, env) = try processArguments(pid)
        try require(args.dropFirst().elementsEqual(["--home", home, "--port", "17700"]) &&
                    env.contains("EDIT_HOME=" + home) && env.contains("EDIT_TRIALS=1") &&
                    env.contains("EDIT_RELAY_URL=https://edit-relay-dev.sphe-g-personal.workers.dev") &&
                    URL(fileURLWithPath: home).resolvingSymlinksInPath().path == home,
                    "Target does not have the isolated Edit launch settings")
        let marker = URL(fileURLWithPath: home).appendingPathComponent("logs/running.json")
        let state = try JSONSerialization.jsonObject(with: Data(contentsOf: marker)) as? [String: Any]
        try require(state?["pid"] as? pid_t == pid && state?["port"] as? Int == 17700,
                    "Native Edit must own the isolated server on port 17700")
        if input {
            try require(NSWorkspace.shared.frontmostApplication?.processIdentifier == pid,
                        "Edit is no longer frontmost")
        }
        let windows = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID)
            as? [[String: Any]] ?? []
        guard let target = windows.first(where: { row in
            (row[kCGWindowNumber as String] as? UInt32) == windowID
        }), target[kCGWindowOwnerPID as String] as? pid_t == pid,
              target[kCGWindowLayer as String] as? Int == 0,
              let bounds = target[kCGWindowBounds as String] as? [String: Any],
              let rect = CGRect(dictionaryRepresentation: bounds as CFDictionary) else {
            throw Failure("Target window is no longer on screen")
        }
        if input {
            let first = windows.first {
                ($0[kCGWindowOwnerPID as String] as? pid_t) == pid &&
                ($0[kCGWindowLayer as String] as? Int) == 0
            }
            try require(first?[kCGWindowNumber as String] as? UInt32 == windowID,
                        "The selected Edit window is no longer first")
        }
        return rect
    }

    func capture() async throws -> (SCContentFilter, SCStreamConfiguration) {
        _ = try verify()
        let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
        guard let window = content.windows.first(where: {
            $0.windowID == windowID && $0.owningApplication?.processID == pid
        }) else { throw Failure("ScreenCaptureKit cannot find the target window") }
        _ = try verify()
        let filter = SCContentFilter(desktopIndependentWindow: window)
        let configuration = SCStreamConfiguration()
        configuration.width = Int(filter.contentRect.width * CGFloat(filter.pointPixelScale)) / 2 * 2
        configuration.height = Int(filter.contentRect.height * CGFloat(filter.pointPixelScale)) / 2 * 2
        configuration.minimumFrameInterval = CMTime(value: 1, timescale: 60)
        configuration.showsCursor = true
        return (filter, configuration)
    }

    func send(_ event: CGEvent?) throws {
        _ = try verify(input: true)
        try require(AXIsProcessTrusted(), "Accessibility permission is missing")
        guard let event else { throw Failure("Cannot create input event") }
        event.postToPid(pid)
    }

    func point(_ command: Command) throws -> CGPoint {
        let rect = try verify(input: true)
        guard let x = command.x, let y = command.y, x >= 0, y >= 0,
              x < rect.width, y < rect.height else { throw Failure("Point is outside the window") }
        return CGPoint(x: rect.minX + x, y: rect.minY + y)
    }

    func move(to destination: CGPoint) async throws {
        let start = CGEvent(source: nil)?.location ?? destination
        for step in 1...12 {
            let rect = try verify(input: true)
            try require(rect.contains(destination), "Window moved during input")
            let fraction = CGFloat(step) / 12
            let point = CGPoint(x: start.x + fraction * (destination.x - start.x),
                                y: start.y + fraction * (destination.y - start.y))
            // Keep emitted motion inside the verified window.
            if rect.contains(point) {
                try mouse(.mouseMoved, at: point)
            }
            try await Task.sleep(for: .milliseconds(15))
        }
    }

    func mouse(_ type: CGEventType, at point: CGPoint) throws {
        try require(tryBoundsContain(point), "Window moved during click")
        // Reject clicks covered by any other normal window.
        let windows = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID)
            as? [[String: Any]] ?? []
        let top = windows.first { row in
            guard row[kCGWindowLayer as String] as? Int == 0,
                  let bounds = row[kCGWindowBounds as String] as? [String: Any]
            else { return false }
            return CGRect(dictionaryRepresentation: bounds as CFDictionary)?.contains(point) == true
        }
        try require(top?[kCGWindowNumber as String] as? UInt32 == windowID, "Click point is covered")
        if type == .mouseMoved {
            _ = try verify(input: true)
            try require(AXIsProcessTrusted(), "Accessibility permission is missing")
            try require(CGWarpMouseCursorPosition(point) == .success, "Cannot position cursor")
        }
        try send(CGEvent(mouseEventSource: nil, mouseType: type,
                         mouseCursorPosition: point, mouseButton: .left))
    }

    func tryBoundsContain(_ point: CGPoint) -> Bool {
        (try? verify(input: true).contains(point)) == true
    }

    func keyboard(_ code: CGKeyCode, down: Bool, flags: CGEventFlags = [], text: String? = nil) throws {
        let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down)
        if let text {
            let utf16 = Array(text.utf16)
            event?.keyboardSetUnicodeString(stringLength: utf16.count, unicodeString: utf16)
        }
        event?.flags = flags
        try send(event)
    }

    func execute(_ command: Command) async throws {
        _ = try verify()
        switch command.op {
        case "move", "click":
            let destination = try point(command)
            try await move(to: destination)
            if command.op == "click" {
                try mouse(.leftMouseDown, at: destination)
                try await Task.sleep(for: .milliseconds(65))
                try mouse(.leftMouseUp, at: destination)
            }
        case "type":
            guard let text = command.text else { throw Failure("Missing text") }
            for character in text {
                try keyboard(0, down: true, text: String(character))
                try keyboard(0, down: false, text: String(character))
                try await Task.sleep(for: .milliseconds(70))
            }
        case "key":
            let codes: [String: CGKeyCode] = [
                "a": 0, "s": 1, "d": 2, "f": 3, "z": 6, "x": 7, "c": 8, "v": 9,
                "r": 15, "return": 36, "tab": 48, "space": 49, "delete": 51, "escape": 53,
                "left": 123, "right": 124, "down": 125, "up": 126
            ]
            let modifiers: [String: CGEventFlags] = [
                "command": .maskCommand, "shift": .maskShift,
                "option": .maskAlternate, "control": .maskControl
            ]
            guard let name = command.key, let code = codes[name] else { throw Failure("Unsupported key") }
            var flags: CGEventFlags = []
            for name in command.modifiers ?? [] {
                guard let flag = modifiers[name] else { throw Failure("Unsupported modifier") }
                flags.insert(flag)
            }
            try keyboard(code, down: true, flags: flags)
            try await Task.sleep(for: .milliseconds(55))
            try keyboard(code, down: false, flags: flags)
        case "bounds":
            let rect = try verify()
            print("{\"width\":\(rect.width),\"height\":\(rect.height)}")
        case "snapshot":
            let url = try output(command, extension: "png")
            let (filter, configuration) = try await capture()
            let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: configuration)
            _ = try verify()
            guard let data = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) else {
                throw Failure("Cannot encode PNG")
            }
            try data.write(to: url, options: .withoutOverwriting)
        case "record":
            try require(recording == nil, "Already recording")
            let url = try output(command, extension: "mp4")
            let (filter, configuration) = try await capture()
            let stream = SCStream(filter: filter, configuration: configuration, delegate: nil)
            let settings = SCRecordingOutputConfiguration()
            settings.outputURL = url
            settings.outputFileType = .mp4
            let delegate = RecordingDelegate()
            let output = SCRecordingOutput(configuration: settings, delegate: delegate)
            self.delegate = delegate
            recording = (stream, output)
            try stream.addRecordingOutput(output)
            try await stream.startCapture()
            try await delegate.started()
        case "stop":
            try await stop()
        default:
            throw Failure("Unknown command")
        }
    }

    var delegate: RecordingDelegate?

    func stop() async throws {
        guard let (stream, _) = recording, let delegate else { return }
        recording = nil
        try await stream.stopCapture()
        try await delegate.finished()
    }

    func output(_ command: Command, extension suffix: String) throws -> URL {
        guard let path = command.path, path.hasPrefix("/"), !FileManager.default.fileExists(atPath: path) else {
            throw Failure("Output requires a new absolute path")
        }
        let url = URL(fileURLWithPath: path)
        try require(url.pathExtension == suffix, "Incorrect output extension")
        return url
    }
}

final class RecordingDelegate: NSObject, SCRecordingOutputDelegate, @unchecked Sendable {
    private let lock = NSLock()
    private var didStart = false
    private var didFinish = false
    private var failure: Error?

    func recordingOutputDidStartRecording(_ recordingOutput: SCRecordingOutput) {
        lock.withLock { didStart = true }
    }

    func recordingOutputDidFinishRecording(_ recordingOutput: SCRecordingOutput) {
        lock.withLock { didFinish = true }
    }

    func recordingOutput(_ recordingOutput: SCRecordingOutput, didFailWithError error: Error) {
        lock.withLock { failure = error }
    }

    func started() async throws { try await wait(forStart: true) }
    func finished() async throws { try await wait(forStart: false) }

    private func wait(forStart: Bool) async throws {
        for _ in 0..<200 {
            let (ready, error) = lock.withLock { (forStart ? didStart : didFinish, failure) }
            if let error { throw error }
            if ready { return }
            try await Task.sleep(for: .milliseconds(50))
        }
        throw Failure(forStart ? "Recording did not start" : "Recording did not finalize")
    }
}

@MainActor
func run() async throws {
    let args = Array(CommandLine.arguments.dropFirst())
    if args == ["preflight"] || args == ["permissions"] {
        if args == ["permissions"] {
            try verificationConsole()
            if !AXIsProcessTrusted() {
                let key = kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String
                _ = AXIsProcessTrustedWithOptions([key: true] as CFDictionary)
            }
            if !CGPreflightScreenCaptureAccess() { _ = CGRequestScreenCaptureAccess() }
        }
        print("Accessibility=\(AXIsProcessTrusted()) ScreenRecording=\(CGPreflightScreenCaptureAccess())")
        try verificationConsole()
        return
    }
    if args.count == 3, args[0] == "windows", let pid = pid_t(args[1]), pid > 0 {
        try verificationConsole()
        let rows = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID)
            as? [[String: Any]] ?? []
        let ids = try rows.filter {
            $0[kCGWindowOwnerPID as String] as? pid_t == pid &&
            $0[kCGWindowLayer as String] as? Int == 0
        }.compactMap { row -> CGWindowID? in
            guard let id = row[kCGWindowNumber as String] as? CGWindowID else { return nil }
            _ = try Driver(pid: pid, executable: args[2], windowID: id)
            return id
        }
        try require(!ids.isEmpty, "No verified Edit window is on screen")
        print(String(decoding: try JSONEncoder().encode(ids), as: UTF8.self))
        return
    }
    guard args.count == 3, let pid = pid_t(args[0]), pid > 0, let window = CGWindowID(args[2]) else {
        throw Failure("Usage: edit-verify preflight | permissions | windows PID ABSOLUTE_EXECUTABLE | PID ABSOLUTE_EXECUTABLE WINDOW_ID")
    }
    let driver = try Driver(pid: pid, executable: args[1], windowID: window)
    try require(AXIsProcessTrusted() && CGPreflightScreenCaptureAccess(), "Run permissions first")
    let monitor = Task { @MainActor in
        while !Task.isCancelled {
            try? await Task.sleep(for: .milliseconds(200))
            if Task.isCancelled { return }
            do { _ = try driver.verify() } catch {
                try? await driver.stop()
                FileHandle.standardError.write(Data("edit-verify: \(error.localizedDescription)\n".utf8))
                exit(1)
            }
        }
    }
    defer { monitor.cancel() }
    do {
        while let line = await Task.detached(operation: { readLine() }).value {
            let command = try JSONDecoder().decode(Command.self, from: Data(line.utf8))
            try await driver.execute(command)
            if command.op != "bounds" { print("{\"ok\":true}") }
            fflush(stdout)
        }
        try await driver.stop()
    } catch {
        try? await driver.stop()
        throw error
    }
}

do {
    try await run()
} catch {
    FileHandle.standardError.write(Data("edit-verify: \(error.localizedDescription)\n".utf8))
    exit(1)
}
