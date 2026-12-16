import Foundation
import XCTest
@testable import ArtemisRUM

private final class ChallengeSender: NSObject, URLAuthenticationChallengeSender {
    func use(_ credential: URLCredential, for challenge: URLAuthenticationChallenge) {}
    func continueWithoutCredential(for challenge: URLAuthenticationChallenge) {}
    func cancel(_ challenge: URLAuthenticationChallenge) {}
}
private final class AuthenticationSpy: NSObject, URLSessionDelegate, @unchecked Sendable {
    private let lock = NSLock()
    private var calls = 0
    var count: Int { lock.lock(); defer { lock.unlock() }; return calls }
    func urlSession(_ session: URLSession, didReceive challenge: URLAuthenticationChallenge,
                    completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        lock.lock(); calls += 1; lock.unlock()
        completionHandler(.performDefaultHandling, nil)
    }
}
final class TransportDelegateTests: XCTestCase {
    func testIngestRedirectIsDeniedEvenWithScopedAuthenticationDelegate() {
        let authentication = AuthenticationSpy()
        let delegate = NoRedirect(authenticationDelegate: authentication)
        let session = URLSession(configuration: .ephemeral, delegate: authentication, delegateQueue: nil)
        defer { session.invalidateAndCancel() }
        let original = URL(string: "https://collector.example/v1/rum/sessions")!
        let task = session.dataTask(with: original)
        let response = HTTPURLResponse(url: original, statusCode: 307, httpVersion: nil, headerFields: ["Location": "https://unapproved.example/"])!
        let finished = expectation(description: "redirect denied")
        delegate.urlSession(session, task: task, willPerformHTTPRedirection: response, newRequest: URLRequest(url: URL(string: "https://unapproved.example/")!)) { request in
            XCTAssertNil(request); finished.fulfill()
        }
        wait(for: [finished], timeout: 1)
        XCTAssertEqual(authentication.count, 0)
    }
    func testCredentialChallengesAreNotForwardedToScopedTrustDelegate() {
        let authentication = AuthenticationSpy()
        let delegate = NoRedirect(authenticationDelegate: authentication)
        let session = URLSession(configuration: .ephemeral, delegate: authentication, delegateQueue: nil)
        defer { session.invalidateAndCancel() }
        let task = session.dataTask(with: URL(string: "https://collector.example/")!)
        for method in [NSURLAuthenticationMethodHTTPBasic, NSURLAuthenticationMethodHTTPDigest, NSURLAuthenticationMethodClientCertificate] {
            let space = URLProtectionSpace(host: "collector.example", port: 443, protocol: "https", realm: "fixture", authenticationMethod: method)
            let challenge = URLAuthenticationChallenge(protectionSpace: space, proposedCredential: URLCredential(user: "must-not-forward", password: "PRIVATE_SENTINEL", persistence: .none), previousFailureCount: 0, failureResponse: nil, error: nil, sender: ChallengeSender())
            let finished = expectation(description: "credential challenge denied")
            delegate.urlSession(session, task: task, didReceive: challenge) { disposition, credential in
                XCTAssertEqual(disposition, .cancelAuthenticationChallenge); XCTAssertNil(credential); finished.fulfill()
            }
            wait(for: [finished], timeout: 1)
        }
        XCTAssertEqual(authentication.count, 0)
    }
}
