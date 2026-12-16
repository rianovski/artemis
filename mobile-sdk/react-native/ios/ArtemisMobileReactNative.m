#import <React/RCTBridgeModule.h>

// The JavaScript calls (src/index.ts); implemented in ArtemisMobileReactNative.swift. The SDK
// starts itself from Info.plist (the ArtemisAutoStart pod), so nothing here starts it.
@interface RCT_EXTERN_MODULE(ArtemisMobileReactNative, NSObject)
RCT_EXTERN_METHOD(startView:(NSString *)name)
RCT_EXTERN_METHOD(stopView)
RCT_EXTERN_METHOD(reportFullyDrawn)
RCT_EXTERN_METHOD(setUser:(NSString *)userId name:(NSString *)name email:(NSString *)email attributes:(NSDictionary *)attributes)
RCT_EXTERN_METHOD(clearUser)
RCT_EXTERN_METHOD(setAttribute:(NSString *)key value:(NSString *)value)
RCT_EXTERN_METHOD(setFeatureFlag:(NSString *)name value:(NSString *)value)
RCT_EXTERN_METHOD(clearFeatureFlags)
RCT_EXTERN_METHOD(setTrackingConsent:(BOOL)granted)
RCT_EXTERN_METHOD(addError:(NSString *)type message:(NSString *)message stack:(NSString *)stack attributes:(NSDictionary *)attributes)
RCT_EXTERN__BLOCKING_SYNCHRONOUS_METHOD(addFatalError:(NSString *)type message:(NSString *)message stack:(NSString *)stack attributes:(NSDictionary *)attributes)
RCT_EXTERN_METHOD(event:(NSString *)name attributes:(NSDictionary *)attributes)
RCT_EXTERN_METHOD(flush)
RCT_EXTERN_METHOD(sessionId:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject)
@end
