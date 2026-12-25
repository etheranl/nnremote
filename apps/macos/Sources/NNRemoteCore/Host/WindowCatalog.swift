import AppKit
import ApplicationServices
import CoreGraphics
import Foundation
import ScreenCaptureKit
import CNNCore

/// macOS 系统权限状态诊断（录屏 + 辅助功能）。
public struct MacPermissionStatus {
    public let screenRecordingGranted: Bool
    public let accessibilityGranted: Bool

    public static func current() -> MacPermissionStatus {
        MacPermissionStatus(
            screenRecordingGranted: CGPreflightScreenCaptureAccess(),
            accessibilityGranted: AXIsProcessTrusted()
        )
    }

    public static func requestScreenRecording() {
        CGRequestScreenCaptureAccess()
    }

    public static func requestAccessibilityPrompt() {
        let key = kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String
        AXIsProcessTrustedWithOptions([key: true] as CFDictionary)
    }
}

/// macOS 窗口枚举、AX 窗口尺寸调整与 CGEvent 输入注入器：
/// - 严格遵循 v2 §3.5 焦点跟随置顶模型（不支持后台无焦点静默点按）；
/// - 每次点击前按目标窗口实时屏幕矩形投影坐标，并在断连/撤权时 100% 合成 KeyUp 释放按键。
public final class MacHostController {
    private let lock = NSLock()
    private var targetsByEpoch: [UInt64: (frame: CGRect, pid: pid_t?)] = [:]
    private var defaultFrame: CGRect = NSScreen.main?.frame ?? CGRect(x: 0, y: 0, width: 1440, height: 900)

    public init() {}

    public func listShareableWindows() async -> [NNRemoteWindowInfo] {
        do {
            let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: false)
            let scale = Float(NSScreen.main?.backingScaleFactor ?? 2.0)
            return content.windows.compactMap { win in
                guard let app = win.owningApplication,
                      win.frame.width >= 80,
                      win.frame.height >= 60,
                      app.bundleIdentifier != Bundle.main.bundleIdentifier else {
                    return nil
                }
                let title = (win.title?.isEmpty == false ? win.title! : app.applicationName)
                return NNRemoteWindowInfo(
                    window_id: UInt64(win.windowID),
                    window_epoch: UInt64(win.windowID),
                    owner_window_id: nil,
                    app_pid: UInt32(max(0, app.processID)),
                    title: "\(app.applicationName) — \(title)",
                    logical_rect: NNRemoteWindowInfo.Rect(
                        x: Int32(win.frame.origin.x),
                        y: Int32(win.frame.origin.y),
                        width: UInt32(max(1, win.frame.width)),
                        height: UInt32(max(1, win.frame.height))
                    ),
                    backing_scale: scale,
                    minimized: !win.isOnScreen,
                    protected_content: false,
                    modal_blocked_by: nil
                )
            }
        } catch {
            return []
        }
    }

    public func registerTarget(windowEpoch: UInt64, frame: CGRect, pid: pid_t?) {
        lock.lock()
        targetsByEpoch[windowEpoch] = (frame, pid)
        lock.unlock()
    }

    public func unregisterTarget(windowEpoch: UInt64) {
        lock.lock()
        targetsByEpoch.removeValue(forKey: windowEpoch)
        lock.unlock()
    }

    /// 焦点跟随激活目标窗口（若应用存在则置前，防止 CGEvent 落到遮挡窗口）。
    public func focusTargetAppIfNeeded(windowEpoch: UInt64) {
        lock.lock()
        let pid = targetsByEpoch[windowEpoch]?.pid
        lock.unlock()
        if let pid, let app = NSRunningApplication(processIdentifier: pid) {
            app.activate()
        }
    }

    /// 通过 `AXUIElement` 调整目标应用主窗口尺寸（需辅助功能权限）。
    public func resizeTarget(windowEpoch: UInt64, logicalWidth: UInt32, logicalHeight: UInt32) {
        guard AXIsProcessTrusted() else { return }
        lock.lock()
        let pid = targetsByEpoch[windowEpoch]?.pid
        lock.unlock()
        guard let pid else { return }

        let appElem = AXUIElementCreateApplication(pid)
        var focusedObj: CFTypeRef?
        guard AXUIElementCopyAttributeValue(appElem, kAXFocusedWindowAttribute as CFString, &focusedObj) == .success,
              let winElem = focusedObj else { return }
        let axWin = winElem as! AXUIElement
        var size = CGSize(width: CGFloat(logicalWidth), height: CGFloat(logicalHeight))
        if let sizeVal = AXValueCreate(.cgSize, &size) {
            AXUIElementSetAttributeValue(axWin, kAXSizeAttribute as CFString, sizeVal)
        }
    }

    /// 注入来自已校验 InputLease 的键鼠事件（按 `event.windowEpoch` 精确路由至对应窗口矩形）。
    public func injectInput(_ event: NNInputEvent) {
        guard AXIsProcessTrusted() else { return }
        lock.lock()
        let frame = targetsByEpoch[event.windowEpoch]?.frame ?? defaultFrame
        lock.unlock()

        let screenPt = CGPoint(
            x: frame.origin.x + CGFloat(event.normX) * frame.size.width,
            y: frame.origin.y + CGFloat(event.normY) * frame.size.height
        )

        switch event.actionKind {
        case UInt8(NN_INPUT_MOUSE_MOVE):
            CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: screenPt, mouseButton: .left)?
                .post(tap: .cghidEventTap)
        case UInt8(NN_INPUT_MOUSE_DOWN):
            focusTargetAppIfNeeded(windowEpoch: event.windowEpoch)
            let isRight = event.button == 2
            CGEvent(
                mouseEventSource: nil,
                mouseType: isRight ? .rightMouseDown : .leftMouseDown,
                mouseCursorPosition: screenPt,
                mouseButton: isRight ? .right : .left
            )?.post(tap: .cghidEventTap)
        case UInt8(NN_INPUT_MOUSE_UP):
            let isRight = event.button == 2
            CGEvent(
                mouseEventSource: nil,
                mouseType: isRight ? .rightMouseUp : .leftMouseUp,
                mouseCursorPosition: screenPt,
                mouseButton: isRight ? .right : .left
            )?.post(tap: .cghidEventTap)
        case UInt8(NN_INPUT_MOUSE_CLICK):
            focusTargetAppIfNeeded(windowEpoch: event.windowEpoch)
            let isRight = event.button == 2
            CGEvent(
                mouseEventSource: nil,
                mouseType: isRight ? .rightMouseDown : .leftMouseDown,
                mouseCursorPosition: screenPt,
                mouseButton: isRight ? .right : .left
            )?.post(tap: .cghidEventTap)
            CGEvent(
                mouseEventSource: nil,
                mouseType: isRight ? .rightMouseUp : .leftMouseUp,
                mouseCursorPosition: screenPt,
                mouseButton: isRight ? .right : .left
            )?.post(tap: .cghidEventTap)
        case UInt8(NN_INPUT_SCROLL):
            if let ev = CGEvent(
                scrollWheelEvent2Source: nil,
                units: .pixel,
                wheelCount: 2,
                wheel1: Int32(event.deltaY),
                wheel2: Int32(event.deltaX),
                wheel3: 0
            ) {
                ev.post(tap: .cghidEventTap)
            }
        case UInt8(NN_INPUT_KEY_DOWN):
            let macKey = nn_hid_to_macos_keycode(event.scancode)
            if macKey >= 0 {
                CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(macKey), keyDown: true)?
                    .post(tap: .cghidEventTap)
            }
        case UInt8(NN_INPUT_KEY_UP):
            let macKey = nn_hid_to_macos_keycode(event.scancode)
            if macKey >= 0 {
                CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(macKey), keyDown: false)?
                    .post(tap: .cghidEventTap)
            }
        case UInt8(NN_INPUT_IME_COMMIT):
            if let text = event.utf8Text, !text.isEmpty,
               let ev = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: true) {
                let utf16 = Array(text.utf16)
                ev.keyboardSetUnicodeString(stringLength: utf16.count, unicodeString: utf16)
                ev.post(tap: .cghidEventTap)
            }
        default:
            break
        }
    }

    /// 断连/失焦/撤权时 100% 释放滞留按键。
    public func releaseKeys(_ scancodes: [UInt32]) {
        guard AXIsProcessTrusted() else { return }
        for code in scancodes {
            let macKey = nn_hid_to_macos_keycode(code)
            if macKey >= 0 {
                CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(macKey), keyDown: false)?
                    .post(tap: .cghidEventTap)
            }
        }
    }
}
