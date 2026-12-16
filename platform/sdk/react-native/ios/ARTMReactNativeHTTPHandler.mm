#import <React/RCTURLRequestHandler.h>
#import <ReactCommon/RCTTurboModule.h>
#import "ArtemisRUMReactNative-Swift.h"

@interface ARTMReactNativeHTTPHandler : NSObject <RCTURLRequestHandler, RCTTurboModule>
@property (nonatomic, weak) RCTModuleRegistry *moduleRegistry;
@end

@implementation ARTMReactNativeHTTPHandler
RCT_EXPORT_MODULE(ArtemisRUMHTTPHandler)
- (BOOL)canHandleRequest:(NSURLRequest *)request { return [ARTMReactNativeHost handlesNetwork:request]; }
- (float)handlerPriority { return 100; }
- (id)sendRequest:(NSURLRequest *)request withDelegate:(id<RCTURLRequestDelegate>)delegate {
  ARTMReactNativeNetworkRequest *token = [ARTMReactNativeHost networkRequest:request];
  __weak id<RCTURLRequestDelegate> weakDelegate = delegate;
  dispatch_queue_t queue = [[self.moduleRegistry moduleForName:"Networking"] methodQueue];
  dispatch_async(queue, ^{
    [token start:^(NSData *data, NSURLResponse *response, NSError *error) {
      id<RCTURLRequestDelegate> strongDelegate = weakDelegate;
      if (response) [strongDelegate URLRequest:token didReceiveResponse:response];
      if (data) [strongDelegate URLRequest:token didReceiveData:data];
      [strongDelegate URLRequest:token didCompleteWithError:error];
    }];
  });
  return token;
}
- (void)cancelRequest:(ARTMReactNativeNetworkRequest *)token { [token cancel]; }
- (std::shared_ptr<facebook::react::TurboModule>)getTurboModule:(const facebook::react::ObjCTurboModule::InitParams &)params { return nullptr; }
@end
