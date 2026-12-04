#import <AppKit/AppKit.h>
#import <Network/Network.h>

// Read local routing state only. The path monitor never connects anywhere.
uint64_t kiln_connection_state(void) {
    static nw_path_monitor_t monitor;
    static bool offline;
    static uint64_t wakes;
    if (!monitor) {
        monitor = nw_path_monitor_create();
        nw_path_monitor_set_queue(monitor, dispatch_get_main_queue());
        nw_path_monitor_set_update_handler(monitor, ^(nw_path_t path) {
            offline = nw_path_get_status(path) != nw_path_status_satisfied;
        });
        nw_path_monitor_start(monitor);
        [NSWorkspace.sharedWorkspace.notificationCenter addObserverForName:NSWorkspaceDidWakeNotification
            object:nil queue:NSOperationQueue.mainQueue usingBlock:^(NSNotification *note) { (void)note; wakes++; }];
    }
    return (wakes << 1) | offline;
}
