#import <AVFoundation/AVFoundation.h>
#import <CoreGraphics/CoreGraphics.h>

typedef bool (*KilnVideoFrame)(void *, const unsigned char *, size_t, unsigned, unsigned, unsigned);

// The generator's asynchronous API replaces the synchronous one from macOS 13;
// wait for it so callers still decode on their own thread.
static CGImageRef copy_frame(AVAssetImageGenerator *generator, CMTime time) {
    if (@available(macOS 13, *)) {
        __block CGImageRef result = NULL;
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        [generator generateCGImageAsynchronouslyForTime:time
            completionHandler:^(CGImageRef image, CMTime actual, NSError *error) {
                (void)actual; (void)error;
                result = CGImageRetain(image);
                dispatch_semaphore_signal(done);
            }];
        dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
        return result;
    }
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    return [generator copyCGImageAtTime:time actualTime:NULL error:NULL];
#pragma clang diagnostic pop
}

// Decode only local files, with bounded dimensions, duration, and retained frames.
bool kiln_video_preview(const char *path, void *context, KilnVideoFrame frame) {
    @autoreleasepool {
        NSURL *url = [NSURL fileURLWithPath:[NSString stringWithUTF8String:path]];
        AVURLAsset *asset = [AVURLAsset URLAssetWithURL:url options:nil];
        double duration = CMTimeGetSeconds(asset.duration);
        if (!isfinite(duration) || duration <= 0 || duration > 60) return false;
        AVAssetImageGenerator *generator = [[AVAssetImageGenerator alloc] initWithAsset:asset];
        generator.appliesPreferredTrackTransform = YES;
        generator.maximumSize = CGSizeMake(384, 384);
        generator.requestedTimeToleranceBefore = kCMTimeZero;
        generator.requestedTimeToleranceAfter = kCMTimeZero;
        unsigned count = MIN(200, MAX(1, (unsigned)ceil(duration * 12)));
        unsigned delay = MAX(1, (unsigned)round(duration * 1000 / count));
        for (unsigned i = 0; i < count; i++) {
            @autoreleasepool {
                CGImageRef image = copy_frame(generator, CMTimeMakeWithSeconds(duration * i / count, 600));
                if (!image) return false;
                size_t width = CGImageGetWidth(image), height = CGImageGetHeight(image);
                if (!width || !height || width > 384 || height > 384) { CGImageRelease(image); return false; }
                NSMutableData *pixels = [NSMutableData dataWithLength:width * height * 4];
                CGColorSpaceRef color = CGColorSpaceCreateDeviceRGB();
                CGContextRef bitmap = CGBitmapContextCreate(pixels.mutableBytes, width, height, 8, width * 4,
                    color, kCGBitmapByteOrder32Little | kCGImageAlphaPremultipliedFirst);
                CGColorSpaceRelease(color);
                if (!bitmap) { CGImageRelease(image); return false; }
                CGContextDrawImage(bitmap, CGRectMake(0, 0, width, height), image);
                CGContextRelease(bitmap);
                CGImageRelease(image);
                if (!frame(context, pixels.bytes, pixels.length, (unsigned)width, (unsigned)height, delay)) return false;
            }
        }
        return true;
    }
}
