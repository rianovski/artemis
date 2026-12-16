#import "ARTMReactNativeModule.h"
#import "ArtemisRUMReactNative-Swift.h"
@implementation ARTMReactNativeModule {
  ARTMReactNativeConnection *_connection;
}
+ (NSString *)moduleName { return @"NativeArtemisRUM"; }
- (instancetype)init { if ((self = [super init])) _connection = [ARTMReactNativeHost connection]; return self; }
- (std::shared_ptr<facebook::react::TurboModule>)getTurboModule:(const facebook::react::ObjCTurboModule::InitParams &)params {
  return std::make_shared<facebook::react::NativeArtemisRUMSpecJSI>(params);
}
- (void)state:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject {
  NSString *value = [_connection state];
  if (value) resolve(value); else reject(@"E_ARTEMIS", @"Native RUM host not installed", nil);
}
- (void)consent:(BOOL)enabled resolve:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject {
  if (!_connection) { reject(@"E_ARTEMIS", @"Native RUM host not installed", nil); return; }
  [_connection consent:enabled completion:^(NSString *value) { if (value) resolve(value); else reject(@"E_ARTEMIS", @"Native RUM operation rejected", nil); }];
}
- (void)resetAccount:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject {
  if (!_connection) { reject(@"E_ARTEMIS", @"Native RUM host not installed", nil); return; }
  [_connection resetAccount:^(NSString *value) { if (value) resolve(value); else reject(@"E_ARTEMIS", @"Native RUM operation rejected", nil); }];
}
- (void)capture:(NSString *)lease kind:(NSString *)kind label:(NSString *)label keys:(NSArray<NSString *> *)keys values:(NSArray<NSNumber *> *)values resolve:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject {
  if (!_connection) { resolve(@NO); return; }
  [_connection capture:lease kind:kind label:label keys:keys values:values completion:^(BOOL accepted) { resolve(@(accepted)); }];
}
- (void)flush:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject {
  if (!_connection) { resolve(@NO); return; }
  [_connection flush:^(BOOL accepted) { resolve(@(accepted)); }];
}
- (void)stats:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject {
  if (!_connection) { reject(@"E_ARTEMIS", @"Native RUM host not installed", nil); return; }
  [_connection stats:^(NSString *value) { if (value) resolve(value); else reject(@"E_ARTEMIS", @"Native RUM operation rejected", nil); }];
}
- (void)invalidate { [_connection invalidate]; }
@end
