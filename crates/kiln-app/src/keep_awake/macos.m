#import <Foundation/Foundation.h>
#include <stdbool.h>

static id<NSObject> activity;

// Hold off idle system and display sleep while `on`, so the screen does not
// dim and lock either.
void kiln_keep_awake(bool on) {
    @autoreleasepool {
        if (on && !activity) {
            activity = [NSProcessInfo.processInfo beginActivityWithOptions:NSActivityIdleSystemSleepDisabled | NSActivityIdleDisplaySleepDisabled
                                                                    reason:@"Agents are working"];
        } else if (!on && activity) {
            [NSProcessInfo.processInfo endActivity:activity];
            activity = nil;
        }
    }
}
