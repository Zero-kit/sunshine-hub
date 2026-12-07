import AppKit
import CoreGraphics
import Foundation

private let extensionOrigin = "chrome-extension://aebniibmjeimbmfmlchdkepaeaejocco/"
private let edge = "com.microsoft.edgemac"
private let input = FileHandle.standardInput
private let output = FileHandle.standardOutput

private func readBytes(_ count: Int) -> Data? {
    var data = Data()
    while data.count < count {
        guard let next = try? input.read(upToCount: count - data.count), !next.isEmpty else { return nil }
        data.append(next)
    }
    return data
}

private func readMessage() -> String? {
    guard let header = readBytes(4) else { return nil }
    let count = Int(header.withUnsafeBytes { $0.loadUnaligned(as: UInt32.self).littleEndian })
    guard count > 0, count <= 4096, let body = readBytes(count),
          let fields = (try? JSONSerialization.jsonObject(with: body)) as? [String: Any] else { return nil }
    return fields["type"] as? String
}

private final class MouseHost {
    private var tap: CFMachPort?
    private var source: CFRunLoopSource?
    private var anchor: CGPoint?
    private var lastHeartbeat = 0.0
    private var nextForegroundCheck = 0.0
    private var deltaX: Int64 = 0
    private var deltaY: Int64 = 0
    private var captureStart: UInt64 = 0
    private var requestedPermission = false
    private let emit: ([String: Any]) -> Void

    init(emit: @escaping ([String: Any]) -> Void) {
        self.emit = emit
    }

    private var foreground: Bool {
        NSWorkspace.shared.frontmostApplication?.bundleIdentifier == edge
    }

    func handle(_ type: String) {
        switch type {
        case "status":
            let permitted = CGPreflightListenEventAccess()
            if !permitted && !requestedPermission {
                requestedPermission = true
                _ = CGRequestListenEventAccess()
            }
            emit(["type": "status", "available": permitted, "reason": permitted ? "" : "permission"])
        case "capture":
            capture()
        case "ping":
            lastHeartbeat = ProcessInfo.processInfo.systemUptime
        case "release":
            release()
        default:
            break
        }
    }

    private func capture() {
        if anchor != nil {
            emit(["type": "state", "captured": true])
            return
        }
        guard foreground, CGPreflightListenEventAccess(), let position = CGEvent(source: nil)?.location else {
            emit(["type": "state", "captured": false])
            return
        }
        let types: [CGEventType] = [.mouseMoved, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged]
        let mask = types.reduce(CGEventMask(0)) { $0 | (1 << $1.rawValue) }
        guard let eventTap = CGEvent.tapCreate(
            tap: .cgSessionEventTap, place: .headInsertEventTap, options: .listenOnly,
            eventsOfInterest: mask,
            callback: { _, type, event, data in
                if let data {
                    Unmanaged<MouseHost>.fromOpaque(data).takeUnretainedValue().observe(type, event)
                }
                return Unmanaged.passUnretained(event)
            },
            userInfo: Unmanaged.passUnretained(self).toOpaque()
        ), let runLoopSource = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, eventTap, 0) else {
            emit(["type": "state", "captured": false])
            return
        }
        self.anchor = position
        captureStart = DispatchTime.now().uptimeNanoseconds
        lastHeartbeat = ProcessInfo.processInfo.systemUptime
        nextForegroundCheck = lastHeartbeat
        self.tap = eventTap
        self.source = runLoopSource
        CFRunLoopAddSource(CFRunLoopGetMain(), runLoopSource, .commonModes)
        CGEvent.tapEnable(tap: eventTap, enable: true)
        emit(["type": "state", "captured": true])
    }

    private func observe(_ type: CGEventType, _ event: CGEvent) {
        guard let anchor else { return }
        if type == .tapDisabledByUserInput || type == .tapDisabledByTimeout {
            release()
            return
        }
        guard event.timestamp >= captureStart else { return }
        let dx = Int64((event.location.x - anchor.x).rounded())
        let dy = Int64((event.location.y - anchor.y).rounded())
        guard dx != 0 || dy != 0 else { return }
        // The next Quartz delta can include repositioning, so calculate motion
        // from the pointer location before moving it back to the anchor.
        guard CGWarpMouseCursorPosition(anchor) == .success else {
            release()
            return
        }
        _ = CGAssociateMouseAndMouseCursorPosition(1)
        deltaX += dx
        deltaY += dy
    }

    func tick() {
        guard anchor != nil else { return }
        let now = ProcessInfo.processInfo.systemUptime
        if now >= nextForegroundCheck {
            nextForegroundCheck = now + 0.05
            if now - lastHeartbeat > 0.7 || !foreground {
                release()
                return
            }
        }
        if deltaX != 0 || deltaY != 0 {
            emit(["type": "move", "x": deltaX, "y": deltaY])
            deltaX = 0
            deltaY = 0
        }
    }

    private func release() {
        if let tap { CGEvent.tapEnable(tap: tap, enable: false) }
        if let source { CFRunLoopRemoveSource(CFRunLoopGetMain(), source, .commonModes) }
        tap = nil
        source = nil
        anchor = nil
        deltaX = 0
        deltaY = 0
        emit(["type": "state", "captured": false])
    }
}

guard CommandLine.arguments.dropFirst().first?.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        == extensionOrigin.trimmingCharacters(in: CharacterSet(charactersIn: "/")) else {
    exit(EXIT_FAILURE)
}
signal(SIGPIPE, SIG_IGN)
private let host = MouseHost { fields in
    guard let body = try? JSONSerialization.data(withJSONObject: fields) else { exit(EXIT_FAILURE) }
    var length = UInt32(body.count).littleEndian
    var frame = withUnsafeBytes(of: &length) { Data($0) }
    frame.append(body)
    do { try output.write(contentsOf: frame) } catch { exit(EXIT_FAILURE) }
}
DispatchQueue.global(qos: .userInitiated).async {
    while let message = readMessage() {
        DispatchQueue.main.async { host.handle(message) }
    }
    DispatchQueue.main.async { exit(EXIT_SUCCESS) }
}
let timer = Timer(timeInterval: 0.008, repeats: true) { _ in host.tick() }
RunLoop.main.add(timer, forMode: .common)
RunLoop.main.run()
