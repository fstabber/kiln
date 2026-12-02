#import <AppKit/AppKit.h>
#import <SystemConfiguration/SystemConfiguration.h>
#include <netinet/in.h>

// Read local routing state only. Reachability never connects to this address.
uint64_t kiln_connection_state(void) {
    static SCNetworkReachabilityRef route;
    static bool initialized;
    static uint64_t wakes;
    if (!initialized) {
        initialized = true;
        struct sockaddr_in address = {0};
        address.sin_len = sizeof(address);
        address.sin_family = AF_INET;
        route = SCNetworkReachabilityCreateWithAddress(NULL, (const struct sockaddr *)&address);
        [NSWorkspace.sharedWorkspace.notificationCenter addObserverForName:NSWorkspaceDidWakeNotification
            object:nil queue:NSOperationQueue.mainQueue usingBlock:^(NSNotification *note) { (void)note; wakes++; }];
    }
    SCNetworkReachabilityFlags flags;
    bool offline = route && SCNetworkReachabilityGetFlags(route, &flags)
        && (!(flags & kSCNetworkReachabilityFlagsReachable)
            || (flags & kSCNetworkReachabilityFlagsConnectionRequired));
    return (wakes << 1) | offline;
}
