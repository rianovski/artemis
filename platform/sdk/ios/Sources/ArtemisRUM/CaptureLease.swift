import Foundation

/// Capture this synchronously when a callback fires, before starting asynchronous work.
/// Passing the lease back to RUM prevents delayed callbacks from crossing consent or account boundaries.
public struct RUMCaptureLease: Sendable, Equatable {
    fileprivate let owner: UUID
    let generation: Int
    fileprivate let revision: Int
}
/// Opaque transition ticket. Only the latest accepted bridge transition may reopen capture.
public struct RUMBridgeFence: Sendable {
    fileprivate let owner: UUID
    fileprivate let transition: UUID
    fileprivate let nativeRevision: Int
}
final class CaptureGate: @unchecked Sendable {
    private let lock = NSLock()
    private let owner = UUID()
    private var generation = 0
    private var revision = 0
    private var enabled = false
    private var bridgeHold: UUID?
    private var nativeRevision = 0
    private var cancellation: (@Sendable () -> Void)?
    func update(generation: Int, enabled: Bool) {
        lock.lock()
        let cancel = (!enabled || self.generation != generation) ? cancellation : nil
        if cancel != nil { cancellation = nil }
        if self.generation != generation { revision += 1 }
        self.generation = generation; self.enabled = enabled; lock.unlock(); cancel?()
    }
    func snapshot() -> RUMCaptureLease? {
        lock.lock(); defer { lock.unlock() }
        return enabled && bridgeHold == nil ? RUMCaptureLease(owner: owner, generation: generation, revision: revision) : nil
    }
    func enabled(for generation: Int) -> Bool { lock.lock(); defer { lock.unlock() }; return enabled && bridgeHold == nil && self.generation == generation }
    func beginBridgeTransition() -> RUMBridgeFence {
        lock.lock()
        let transition = UUID(); bridgeHold = transition; revision += 1
        let fence = RUMBridgeFence(owner: owner, transition: transition, nativeRevision: nativeRevision)
        let cancel = cancellation; cancellation = nil
        lock.unlock(); cancel?()
        return fence
    }
    func beginNativeTransition() -> Bool {
        lock.lock(); defer { lock.unlock() }
        nativeRevision += 1
        let held = bridgeHold != nil
        if held { enabled = false; revision += 1 }
        bridgeHold = nil
        return held
    }
    func permitsBridgeControl(_ fence: RUMBridgeFence) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return bridgeHold != nil && fence.owner == owner && fence.nativeRevision == nativeRevision
    }
    func completeBridgeTransition(_ fence: RUMBridgeFence) -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard fence.owner == owner, fence.nativeRevision == nativeRevision, fence.transition == bridgeHold else { return false }
        bridgeHold = nil
        return true
    }
    func pause() {
        lock.lock(); enabled = false; revision += 1; let cancel = cancellation; cancellation = nil; lock.unlock(); cancel?()
    }
    func registerCancellation(generation: Int, cancel: @escaping @Sendable () -> Void) {
        lock.lock()
        if enabled && bridgeHold == nil && self.generation == generation { cancellation = cancel; lock.unlock() }
        else { lock.unlock(); cancel() }
    }
    func clearCancellation(generation: Int) { lock.lock(); if self.generation == generation { cancellation = nil }; lock.unlock() }
    func owns(_ lease: RUMCaptureLease) -> Bool { lock.lock(); defer { lock.unlock() }; return lease.owner == owner && lease.revision == revision }
}
