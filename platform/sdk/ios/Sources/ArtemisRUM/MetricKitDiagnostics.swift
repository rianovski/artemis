#if canImport(MetricKit) && os(iOS)
import Foundation
import MetricKit

/// OS-delivered diagnostics describe a historical reporting interval, not the current session.
public struct HistoricalDiagnosticSummary: Sendable {
    public let intervalStart: Date
    public let intervalEnd: Date
    public let crashCount: Int
    public let hangCount: Int
    public let cpuExceptionCount: Int
    public let diskWriteExceptionCount: Int
    public let provenance = "MetricKit_MXDiagnosticPayload"
}
/// Retain for application lifetime. Raw call stacks and payload JSON never enter RUM queues.
/// The sink handles historical build/session matching separately; current-session attribution is unavailable.
public final class MetricKitDiagnostics: NSObject, MXMetricManagerSubscriber, @unchecked Sendable {
    private let client: RUMClient
    private let sink: @Sendable (HistoricalDiagnosticSummary) -> Void
    public init(client: RUMClient, sink: @escaping @Sendable (HistoricalDiagnosticSummary) -> Void) {
        self.client = client; self.sink = sink; super.init(); MXMetricManager.shared.add(self)
    }
    deinit { MXMetricManager.shared.remove(self) }
    public func didReceive(_ payloads: [MXDiagnosticPayload]) {
        guard let lease = client.captureLease() else { return }
        let summaries = payloads.prefix(32).map { payload in
            HistoricalDiagnosticSummary(intervalStart: payload.timeStampBegin, intervalEnd: payload.timeStampEnd,
                crashCount: payload.crashDiagnostics?.count ?? 0, hangCount: payload.hangDiagnostics?.count ?? 0,
                cpuExceptionCount: payload.cpuExceptionDiagnostics?.count ?? 0, diskWriteExceptionCount: payload.diskWriteExceptionDiagnostics?.count ?? 0)
        }
        Task { [client, sink] in
            await client.deliverDiagnostics(lease) { for summary in summaries { sink(summary) } }
        }
    }
}
#endif
