#import <Foundation/Foundation.h>
#import "ArtemisRUM-Swift.h"

static ARTMClient *client;
static void require(BOOL value, const char *stage) {
    if (!value) { fprintf(stderr, "Objective-C fixture failed: %s\n", stage); exit(1); }
}
static void finish(void) {
    [client getStatsWithCompletion:^(NSDictionary *stats, NSError *error) {
        require(error == nil && [stats[@"sent"] integerValue] == 4, "stats");
        [client resetAccountWithCompletion:^(NSError *resetError) {
            require(resetError == nil, "account reset");
            [client recordView:@"/objc/new-account"];
            [client flushWithCompletion:^(NSError *flushError) {
                require(flushError == nil, "new account flush");
                [client stopWithCompletion:^(NSError *stopError) {
                    require(stopError == nil, "stop");
                    [client recordAction:@"must_not_capture_after_stop" attributes:@{}];
                    [client getStatsWithCompletion:^(NSDictionary *finalStats, NSError *finalError) {
                        require(finalError == nil && [finalStats[@"sent"] integerValue] == 5 && [finalStats[@"queuedItems"] integerValue] == 0, "stopped stats");
                        puts("{\"objective_c\":true,\"sent\":5,\"ordered\":true,\"revoked\":true}"); exit(0);
                    }];
                }];
            }];
        }];
    }];
}
int main(int argc, const char *argv[]) {
    @autoreleasepool {
        require(argc == 2, "endpoint argument");
        NSError *error = nil;
        client = [[ARTMClient alloc] initWithEndpoint:[NSURL URLWithString:@(argv[1])] projectKey:@"public-objective-c-fixture-key-0001" application:@"objc-fixture" release:@"internal" buildID:@"clang-fixture-1" allowedAttributes:@[@"safe", @"password"] error:&error];
        require(client != nil && error == nil, "initialization");
        [client recordView:@"must_not_capture_before_grant"];
        [client recordEvent:(ARTMEventKind)999 name:@"invalid_kind_must_not_crash" attributes:@{}];
        [client setRUMConsent:YES completion:^(NSError *grantError) {
            require(grantError == nil, "grant completion");
            dispatch_assert_queue(dispatch_get_main_queue());
            [client recordView:@"/objc/:screen?PRIVATE_SENTINEL"];
            [client recordAction:@"objc_action" attributes:@{@"safe": @"approved?PRIVATE_SENTINEL", @"password": @"PRIVATE_SENTINEL"}];
            [client recordHandledError:[NSError errorWithDomain:@"PRIVATE_SENTINEL" code:7 userInfo:@{NSLocalizedDescriptionKey:@"PRIVATE_SENTINEL"}]];
            [client recordEvent:ARTMEventKindCustom name:@"objc_custom" attributes:@{@"safe": @YES}];
            [client flushWithCompletion:^(NSError *flushError) { require(flushError == nil, "flush"); finish(); }];
        }];
    }
    dispatch_main();
}
