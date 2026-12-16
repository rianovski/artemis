#include "ArtemisAutoStart.h"

// Defined in Swift (AutoStart.swift, @_cdecl). It only reads Info.plist and
// waits for the app to finish launching: nothing of UIKit exists yet here.
extern void artemis_mobile_auto_start(void);

__attribute__((constructor)) static void artemis_mobile_load(void) {
    artemis_mobile_auto_start();
}
