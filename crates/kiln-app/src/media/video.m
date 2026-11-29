#import <AVFoundation/AVFoundation.h>
#import <CoreGraphics/CoreGraphics.h>

typedef bool (*KilnVideoFrame)(void *, const unsigned char *, size_t, unsigned, unsigned, unsigned);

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
                CGImageRef image = [generator copyCGImageAtTime:CMTimeMakeWithSeconds(duration * i / count, 600)
                    actualTime:NULL error:NULL];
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
