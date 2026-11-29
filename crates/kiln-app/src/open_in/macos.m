#import <AppKit/AppKit.h>
#include <stdlib.h>
#include <string.h>

// The installed app's path for a bundle id, or NULL. The caller frees it with kiln_open_in_free.
char *kiln_open_in_app_path(const char *bundle) {
    @autoreleasepool {
        NSURL *url = [NSWorkspace.sharedWorkspace URLForApplicationWithBundleIdentifier:@(bundle)];
        return url.path ? strdup(url.path.fileSystemRepresentation) : NULL;
    }
}

// The app's icon as a PNG of `size` pixels square, or NULL. The caller frees it with kiln_open_in_free.
uint8_t *kiln_open_in_app_icon(const char *path, uint32_t size, size_t *len) {
    @autoreleasepool {
        NSImage *icon = [NSWorkspace.sharedWorkspace iconForFile:@(path)];
        NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL pixelsWide:size pixelsHigh:size
            bitsPerSample:8 samplesPerPixel:4 hasAlpha:YES isPlanar:NO colorSpaceName:NSDeviceRGBColorSpace bytesPerRow:0 bitsPerPixel:0];
        if (!icon || !rep) return NULL;
        NSGraphicsContext *context = [NSGraphicsContext graphicsContextWithBitmapImageRep:rep];
        [NSGraphicsContext saveGraphicsState];
        NSGraphicsContext.currentContext = context;
        [icon drawInRect:NSMakeRect(0, 0, size, size) fromRect:NSZeroRect operation:NSCompositingOperationCopy fraction:1];
        [NSGraphicsContext restoreGraphicsState];
        NSData *png = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
        if (!png.length) return NULL;
        uint8_t *bytes = malloc(png.length);
        memcpy(bytes, png.bytes, png.length);
        *len = png.length;
        return bytes;
    }
}

void kiln_open_in_free(void *pointer) { free(pointer); }
