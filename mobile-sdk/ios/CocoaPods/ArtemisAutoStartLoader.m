#import <Foundation/Foundation.h>

// Defined in Swift (Sources/ArtemisMobile/AutoStart.swift, @_cdecl).
extern void artemis_mobile_auto_start(void);

// CocoaPods links pods statically by default (React Native apps always), and a static link
// drops the C constructor in autostart.c because nothing refers to it. CocoaPods passes
// -ObjC, which keeps every Objective-C class, so this +load starts the SDK instead.
// When both run (dynamic frameworks), the second call does nothing.
@interface ArtemisAutoStartLoader : NSObject
@end

@implementation ArtemisAutoStartLoader
+ (void)load
{
    artemis_mobile_auto_start();
}
@end
