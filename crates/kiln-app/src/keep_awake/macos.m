#import <Foundation/Foundation.h>
#include <stdbool.h>

static id<NSObject> activity;

// Hold off idle system sleep while `on`; the display may still sleep.
void kiln_keep_awake(bool on) {
    @autoreleasepool {
        if (on && !activity) {
            activity = [NSProcessInfo.processInfo beginActivityWithOptions:NSActivityIdleSystemSleepDisabled
                                                                    reason:@"Agents are working"];
        } else if (!on && activity) {
            [NSProcessInfo.processInfo endActivity:activity];
            activity = nil;
        }
    }
}
