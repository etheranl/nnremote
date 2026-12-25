import AppKit
import CoreGraphics
import Foundation

/// macOS 原生显示分辨率管理器（基于 CoreGraphics，无需虚拟显卡驱动即可即时切换任意支持分辨率，并在断开会话后自动恢复原状）：
/// - 自动将主显示器（`CGMainDisplayID()`）固定在 `display_index = 0`；
/// - 枚举并去重各逻辑分辨率（优先保留 Retina HiDPI 与高刷新率模式）；
/// - 首次变更某显示器前快照原始 `CGDisplayMode`，断连或停止共享时自动还原。
public final class MacDisplayManager: @unchecked Sendable {
    private let lock = NSLock()
    private var savedOriginalModes: [UInt32: CGDisplayMode] = [:]

    public init() {}

    /// 返回当前作为控制端使用的 Mac 屏幕分辨率（用于「自适应客户端分辨率」）。
    public static func primaryClientResolution() -> (width: UInt32, height: UInt32) {
        if let screen = NSScreen.main ?? NSScreen.screens.first {
            // 优先使用逻辑点分辨率的 1x/2x 合适尺寸，避免在 4K Retina Mac 上向普通 1080p/2K Windows 强求 3456×2234
            let frame = screen.frame
            let scale = screen.backingScaleFactor
            let physW = UInt32(max(800, Int(round(frame.width * scale))))
            let physH = UInt32(max(600, Int(round(frame.height * scale))))
            return (physW, physH)
        }
        return (1920, 1080)
    }

    private func orderedActiveDisplayIds() -> [CGDirectDisplayID] {
        var count: UInt32 = 0
        guard CGGetActiveDisplayList(0, nil, &count) == .success, count > 0 else {
            return [CGMainDisplayID()]
        }
        var ids = Array(repeating: CGDirectDisplayID(0), count: Int(count))
        guard CGGetActiveDisplayList(count, &ids, &count) == .success else {
            return [CGMainDisplayID()]
        }
        let mainId = CGMainDisplayID()
        let active = Array(ids.prefix(Int(count)))
        return active.sorted { a, b in
            if a == mainId { return true }
            if b == mainId { return false }
            let ba = CGDisplayBounds(a)
            let bb = CGDisplayBounds(b)
            if ba.origin.x != bb.origin.x { return ba.origin.x < bb.origin.x }
            return ba.origin.y < bb.origin.y
        }
    }

    private func displayId(forIndex index: UInt32) -> CGDirectDisplayID? {
        let list = orderedActiveDisplayIds()
        let idx = Int(index)
        guard idx >= 0, idx < list.count else { return nil }
        return list[idx]
    }

    private func usableModes(for displayId: CGDirectDisplayID) -> [CGDisplayMode] {
        let opts: CFDictionary = [kCGDisplayShowDuplicateLowResolutionModes: kCFBooleanTrue as Any] as CFDictionary
        guard let all = CGDisplayCopyAllDisplayModes(displayId, opts) as? [CGDisplayMode] else {
            return []
        }
        return all.filter { mode in
            mode.isUsableForDesktopGUI() && mode.width >= 800 && mode.height >= 600
        }
    }

    /// 枚举指定显示器的当前分辨率与去重后的全部可用分辨率（优先 HiDPI 与高刷）。
    public func getDisplayModes(displayIndex: UInt32) -> NNDisplayModesInfo {
        guard let did = displayId(forIndex: displayIndex),
              let cur = CGDisplayCopyDisplayMode(did) else {
            return NNDisplayModesInfo(
                display_index: displayIndex,
                supported: false,
                current_width: 0,
                current_height: 0,
                current_refresh_hz: 0,
                native_width: 0,
                native_height: 0,
                modes: []
            )
        }

        let curW = UInt32(cur.width)
        let curH = UInt32(cur.height)
        let curHz = UInt32(max(60, Int(round(cur.refreshRate))))

        let orig = lock.withLock { savedOriginalModes[displayIndex] }
        let nativeW = UInt32(orig?.width ?? cur.width)
        let nativeH = UInt32(orig?.height ?? cur.height)

        var bestBySize: [UInt64: (mode: CGDisplayMode, isHiDPI: Bool, hz: UInt32)] = [:]
        for m in usableModes(for: did) {
            let w = UInt32(m.width)
            let h = UInt32(m.height)
            let key = (UInt64(w) << 32) | UInt64(h)
            let hiDPI = m.pixelWidth > m.width
            let hz = UInt32(max(60, Int(round(m.refreshRate))))
            if let prev = bestBySize[key] {
                if (hiDPI && !prev.isHiDPI) || (hiDPI == prev.isHiDPI && hz > prev.hz) {
                    bestBySize[key] = (m, hiDPI, hz)
                }
            } else {
                bestBySize[key] = (m, hiDPI, hz)
            }
        }

        let modes = bestBySize.values
            .map { NNDisplayMode(width: UInt32($0.mode.width), height: UInt32($0.mode.height), refresh_hz: $0.hz) }
            .sorted { a, b in
                let areaA = UInt64(a.width) * UInt64(a.height)
                let areaB = UInt64(b.width) * UInt64(b.height)
                if areaA != areaB { return areaA > areaB }
                return a.width > b.width
            }

        return NNDisplayModesInfo(
            display_index: displayIndex,
            supported: !modes.isEmpty,
            current_width: curW,
            current_height: curH,
            current_refresh_hz: curHz,
            native_width: nativeW,
            native_height: nativeH,
            modes: modes
        )
    }

    /// 切换指定显示器的分辨率（`width == 0 && height == 0` 时立即恢复会话前原始分辨率）。
    public func setDisplayMode(
        displayIndex: UInt32,
        width: UInt32,
        height: UInt32,
        refreshHz: UInt32,
        restoreOnDisconnect: Bool
    ) -> NNDisplayModesInfo? {
        guard let did = displayId(forIndex: displayIndex) else { return nil }

        if width == 0 && height == 0 {
            restoreDisplay(displayIndex: displayIndex)
            return getDisplayModes(displayIndex: displayIndex)
        }

        let candidates = usableModes(for: did)
        guard let targetMode = pickBestMode(candidates: candidates, targetW: Int(width), targetH: Int(height), preferHz: Double(refreshHz)) else {
            return nil
        }

        if restoreOnDisconnect, let cur = CGDisplayCopyDisplayMode(did) {
            lock.withLock {
                if savedOriginalModes[displayIndex] == nil {
                    savedOriginalModes[displayIndex] = cur
                }
            }
        }

        let err = CGDisplaySetDisplayMode(did, targetMode, nil)
        guard err == .success else { return nil }
        return getDisplayModes(displayIndex: displayIndex)
    }

    public func restoreDisplay(displayIndex: UInt32) {
        guard let orig = lock.withLock({ savedOriginalModes.removeValue(forKey: displayIndex) }),
              let did = displayId(forIndex: displayIndex) else {
            return
        }
        _ = CGDisplaySetDisplayMode(did, orig, nil)
    }

    /// 会话断开或停止本机共享时自动还原所有被临时切换过的显示器分辨率。
    public func restoreAllDisplays() {
        let saved = lock.withLock { () -> [(UInt32, CGDisplayMode)] in
            let pairs = Array(savedOriginalModes)
            savedOriginalModes.removeAll()
            return pairs
        }
        for (idx, orig) in saved {
            if let did = displayId(forIndex: idx) {
                _ = CGDisplaySetDisplayMode(did, orig, nil)
            }
        }
    }

    private func pickBestMode(
        candidates: [CGDisplayMode],
        targetW: Int,
        targetH: Int,
        preferHz: Double
    ) -> CGDisplayMode? {
        guard !candidates.isEmpty, targetW > 0, targetH > 0 else { return nil }
        let targetAspect = Double(targetW) / Double(targetH)
        let targetArea = Double(targetW) * Double(targetH)

        // 先尝试精确匹配逻辑尺寸或物理像素尺寸
        let exact = candidates.filter {
            ($0.width == targetW && $0.height == targetH) || ($0.pixelWidth == targetW && $0.pixelHeight == targetH)
        }
        if !exact.isEmpty {
            return exact.max { a, b in
                let aHi = a.pixelWidth > a.width
                let bHi = b.pixelWidth > b.width
                if aHi != bHi { return !aHi }
                return a.refreshRate < b.refreshRate
            }
        }

        return candidates.min { a, b in
            func score(_ m: CGDisplayMode) -> (Int, Double, Int) {
                let aspect = Double(m.width) / Double(max(1, m.height))
                let diff = abs(aspect - targetAspect) / targetAspect
                let bucket = diff <= 0.04 ? 0 : (diff <= 0.12 ? 1 : 2)
                let dist = Double(abs(m.width - targetW) + abs(m.height - targetH)) * 1000.0
                    + abs(Double(m.width * m.height) - targetArea) / 4096.0
                let hiPenalty = (m.pixelWidth > m.width) ? 0 : 1
                let hzBonus = (preferHz > 0 && m.refreshRate >= preferHz) ? 0 : 1
                return (bucket, dist, hiPenalty * 2 + hzBonus)
            }
            let sa = score(a)
            let sb = score(b)
            if sa.0 != sb.0 { return sa.0 < sb.0 }
            if sa.1 != sb.1 { return sa.1 < sb.1 }
            return sa.2 < sb.2
        }
    }
}
