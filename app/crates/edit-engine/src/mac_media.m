// The C boundary owns its objects and drains temporary objects on every frame.
// No decoded-frame array, raw-video pipe, or codec process lives behind it.
#import <AVFoundation/AVFoundation.h>
#include <stdatomic.h>
#import <Accelerate/Accelerate.h>
#import <CoreImage/CoreImage.h>
#import <ImageIO/ImageIO.h>
#import <Vision/Vision.h>
#import <VideoToolbox/VideoToolbox.h>
#import <Security/Security.h>

// Frame `index`'s time at `fps` on a 600000 timescale, exactly: every common rate
// (24, 25, 30, 60 and their NTSC 1000/1001) is a whole number of ticks a frame.
// CMTimeMakeWithSeconds(index / fps) landed a tick either side on about one
// frame in ten (kenobi, Nov 17), and FFmpeg's comparisons, which pair frames
// by time, paired those with their neighbours.
static CMTime frame_time(int64_t index, double fps) {
    return CMTimeMake((int64_t)llround((double)index * (600000.0 / fps)), 600000);
}

// Compare twice the requested time to the sum of the source timestamps.
// A fine multiple of the sum's timescale represents the tie exactly. Rounding
// the request to that scale absorbs sub-nanosecond floating-point error at a midpoint.
static BOOL at_or_after_midpoint(double time, CMTime before, CMTime after) {
    CMTime sum = CMTimeAdd(before, after);
    if (!CMTIME_IS_NUMERIC(sum)) return NO;
    CMTimeScale scale = (kCMTimeMaxTimescale / sum.timescale) * sum.timescale;
    CMTime twice = CMTimeMake((int64_t)llround(2.0 * time * scale), scale);
    return CMTimeCompare(twice, sum) >= 0;
}

static void fail(char *error, size_t capacity, NSString *message) {
    if (capacity) snprintf(error, capacity, "%s", message.UTF8String ?: "AVFoundation failed");
}

// The synchronous bridge runs on the export's thread, which owns the Stop signal.
extern int edit_export_cancelled(void);

static BOOL export_cancelled(char *error, size_t capacity) {
    if (!edit_export_cancelled()) return NO;
    fail(error, capacity, @"cancelled");
    return YES;
}

// End on completion, Stop or the original finish deadline. AVFoundation's
// completion block owns the semaphore even if Stop returns first.
static BOOL finish_export_writer(AVAssetWriter *writer, NSString *encoder, char *error, size_t capacity) {
    if (export_cancelled(error, capacity)) return NO;
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    [writer finishWritingWithCompletionHandler:^{ dispatch_semaphore_signal(done); }];
    NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:60];
    while (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 100 * NSEC_PER_MSEC))) {
        if (export_cancelled(error, capacity)) return NO;
        if (deadline.timeIntervalSinceNow < 0) {
            fail(error, capacity, [encoder stringByAppendingString:@" finish timed out"]);
            return NO;
        }
    }
    if (writer.status != AVAssetWriterStatusCompleted) {
        fail(error, capacity, writer.error.localizedDescription);
        return NO;
    }
    return YES;
}

// AVFoundation, VideoToolbox, Vision and ImageIO can throw an Objective-C
// exception (an AVAssetWriter asked to end a session it has failed or
// finished, a frame processor that gives up), and one can't cross into Rust:
// it unwound through the engine's frames to a render thread's start, where
// Rust aborts the whole process ("Rust cannot catch foreign exceptions",
// CI's Mac, Nov 11, caught under lldb; four SIGTRAPs in Check that day). Each
// bridge call that reaches them catches it here, says it on stderr and returns
// it as its error, so an export tries FFmpeg instead of the server dying.
static void caught(NSException *exception, const char *where, char *error, size_t capacity) {
    NSString *said = [NSString stringWithFormat:@"%@ (%@)", exception.reason ?: @"no reason given", exception.name];
    fprintf(stderr, "edit: %s threw %s\n", where, said.UTF8String ?: "an exception");
    if (error && capacity) fail(error, capacity, [NSString stringWithFormat:@"Native media framework stopped: %@", said]);
}

static int edit_image_info_unguarded(const char *path, uint32_t *width, uint32_t *height) {
    @autoreleasepool {
        CGImageSourceRef source = CGImageSourceCreateWithURL((__bridge CFURLRef)[NSURL fileURLWithPath:@(path)], NULL);
        if (!source) return 0;
        NSDictionary *properties = CFBridgingRelease(CGImageSourceCopyPropertiesAtIndex(source, 0, NULL));
        *width = [properties[(id)kCGImagePropertyPixelWidth] unsignedIntValue];
        *height = [properties[(id)kCGImagePropertyPixelHeight] unsignedIntValue];
        unsigned orientation = [properties[(id)kCGImagePropertyOrientation] unsignedIntValue];
        if (orientation >= 5 && orientation <= 8) { uint32_t swap = *width; *width = *height; *height = swap; }
        CFRelease(source);
        return *width > 0 && *height > 0;
    }
}
int edit_image_info(const char *path, uint32_t *width, uint32_t *height) {
    @try { return edit_image_info_unguarded(path, width, height); } @catch (NSException *exception) { caught(exception, "edit_image_info", NULL, 0); return 0; }
}

static int edit_image_frame_unguarded(const char *path, uint32_t width, uint32_t height, uint8_t *rgba, size_t length) {
    @autoreleasepool {
        if (length != (size_t)width * height * 4) return 0;
        CGImageSourceRef source = CGImageSourceCreateWithURL((__bridge CFURLRef)[NSURL fileURLWithPath:@(path)], NULL);
        if (!source) return 0;
        CGImageRef image = CGImageSourceCreateThumbnailAtIndex(source, 0, (__bridge CFDictionaryRef)@{
            (id)kCGImageSourceCreateThumbnailFromImageAlways: @YES,
            (id)kCGImageSourceCreateThumbnailWithTransform: @YES,
            (id)kCGImageSourceThumbnailMaxPixelSize: @(MAX(width, height))
        });
        CFRelease(source);
        if (!image) return 0;
        CGColorSpaceRef color = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        CGContextRef context = CGBitmapContextCreate(rgba, width, height, 8, width * 4, color,
            kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
        CGColorSpaceRelease(color);
        if (!context) { CGImageRelease(image); return 0; }
        CGContextSetBlendMode(context, kCGBlendModeCopy);
        CGContextDrawImage(context, CGRectMake(0, 0, width, height), image);
        CGContextRelease(context);
        CGImageRelease(image);
        // The shared renderer uses straight RGBA, as createImageBitmap does.
        for (size_t i = 0; i < length; i += 4) {
            unsigned alpha = rgba[i + 3];
            if (alpha > 0 && alpha < 255) {
                for (size_t c = 0; c < 3; c++) rgba[i + c] = MIN(255, (rgba[i + c] * 255 + alpha / 2) / alpha);
            }
        }
        return 1;
    }
}
int edit_image_frame(const char *path, uint32_t width, uint32_t height, uint8_t *rgba, size_t length) {
    @try { return edit_image_frame_unguarded(path, width, height, rgba, length); } @catch (NSException *exception) { caught(exception, "edit_image_frame", NULL, 0); return 0; }
}

static int edit_image_thumbnail_unguarded(const char *path, const char *output) {
    @autoreleasepool {
        CGImageSourceRef source = CGImageSourceCreateWithURL((__bridge CFURLRef)[NSURL fileURLWithPath:@(path)], NULL);
        if (!source) return 0;
        CGImageRef image = CGImageSourceCreateThumbnailAtIndex(source, 0, (__bridge CFDictionaryRef)@{
            (id)kCGImageSourceCreateThumbnailFromImageAlways: @YES,
            (id)kCGImageSourceCreateThumbnailWithTransform: @YES,
            (id)kCGImageSourceThumbnailMaxPixelSize: @320
        });
        CFRelease(source);
        if (!image) return 0;
        CGImageDestinationRef dest = CGImageDestinationCreateWithURL((__bridge CFURLRef)[NSURL fileURLWithPath:@(output)], CFSTR("public.jpeg"), 1, NULL);
        if (!dest) { CGImageRelease(image); return 0; }
        CGImageDestinationAddImage(dest, image, (__bridge CFDictionaryRef)@{(id)kCGImageDestinationLossyCompressionQuality:@0.85});
        BOOL ok = CGImageDestinationFinalize(dest);
        CFRelease(dest);
        CGImageRelease(image);
        return ok;
    }
}
int edit_image_thumbnail(const char *path, const char *output) {
    @try { return edit_image_thumbnail_unguarded(path, output); } @catch (NSException *exception) { caught(exception, "edit_image_thumbnail", NULL, 0); return 0; }
}

// Encodes an opaque RGBA picture (rows `stride` bytes apart) as JPEG (`jpeg`,
// at `quality`) or PNG. Returns a CFData the caller releases with
// edit_data_release, or NULL.
static void *edit_image_encode_unguarded(const uint8_t *rgba, uint32_t width, uint32_t height, size_t stride,
                        int jpeg, double quality) {
    @autoreleasepool {
        if (!width || !height || stride < (size_t)width * 4) return NULL;
        CFDataRef pixels = CFDataCreate(NULL, rgba, stride * height);
        CGDataProviderRef provider = CGDataProviderCreateWithCFData(pixels);
        CFRelease(pixels);
        CGColorSpaceRef color = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        CGImageRef image = CGImageCreate(width, height, 8, 32, stride, color,
            kCGImageAlphaNoneSkipLast | kCGBitmapByteOrder32Big, provider, NULL, false,
            kCGRenderingIntentDefault);
        CGColorSpaceRelease(color);
        CGDataProviderRelease(provider);
        if (!image) return NULL;
        CFMutableDataRef out = CFDataCreateMutable(NULL, 0);
        CGImageDestinationRef dest = CGImageDestinationCreateWithData(out,
            jpeg ? CFSTR("public.jpeg") : CFSTR("public.png"), 1, NULL);
        BOOL ok = NO;
        if (dest) {
            NSDictionary *options = jpeg ? @{(id)kCGImageDestinationLossyCompressionQuality: @(quality)} : @{};
            CGImageDestinationAddImage(dest, image, (__bridge CFDictionaryRef)options);
            ok = CGImageDestinationFinalize(dest);
            CFRelease(dest);
        }
        CGImageRelease(image);
        if (!ok) { CFRelease(out); return NULL; }
        return (void *)out;
    }
}
void *edit_image_encode(const uint8_t *rgba, uint32_t width, uint32_t height, size_t stride,
                        int jpeg, double quality) {
    @try { return edit_image_encode_unguarded(rgba, width, height, stride, jpeg, quality); } @catch (NSException *exception) { caught(exception, "edit_image_encode", NULL, 0); return NULL; }
}

const uint8_t *edit_data_bytes(void *data) { return CFDataGetBytePtr((CFDataRef)data); }
size_t edit_data_length(void *data) { return (size_t)CFDataGetLength((CFDataRef)data); }
void edit_data_release(void *data) { CFRelease((CFDataRef)data); }

// Faces in a BGRA picture (Vision's face rectangles, profiles included): up
// to `max` of them into `out` as x0, y0, x1, y1 (0..1 from the top left) and
// confidence, `count` set to how many. The pixels are only read during the call.
static int edit_faces_unguarded(const uint8_t *bgra, uint32_t width, uint32_t height, size_t stride,
               float *out, size_t max, size_t *count) {
    @autoreleasepool {
        *count = 0;
        if (!width || !height || stride < (size_t)width * 4) return 0;
        CVPixelBufferRef pixel = NULL;
        if (CVPixelBufferCreateWithBytes(kCFAllocatorDefault, width, height, kCVPixelFormatType_32BGRA,
                (void *)bgra, stride, NULL, NULL, NULL, &pixel) != kCVReturnSuccess || !pixel) {
            return 0;
        }
        VNDetectFaceRectanglesRequest *request = [VNDetectFaceRectanglesRequest new];
        VNImageRequestHandler *handler = [[VNImageRequestHandler alloc] initWithCVPixelBuffer:pixel options:@{}];
        NSError *problem = nil;
        BOOL ok = [handler performRequests:@[request] error:&problem];
        CVPixelBufferRelease(pixel);
        if (!ok) return 0;
        for (VNFaceObservation *face in request.results) {
            if (*count >= max) break;
            CGRect box = face.boundingBox;  // 0..1, origin at the bottom left
            float *o = out + *count * 5;
            o[0] = box.origin.x;
            o[1] = 1.0 - (box.origin.y + box.size.height);
            o[2] = box.origin.x + box.size.width;
            o[3] = 1.0 - box.origin.y;
            o[4] = face.confidence;
            *count += 1;
        }
        return 1;
    }
}
int edit_faces(const uint8_t *bgra, uint32_t width, uint32_t height, size_t stride,
               float *out, size_t max, size_t *count) {
    @try { return edit_faces_unguarded(bgra, width, height, stride, out, max, count); } @catch (NSException *exception) { caught(exception, "edit_faces", NULL, 0); return 0; }
}

// A picture's subject lifted out (Vision's foreground instances, what Photos'
// "Copy Subject" does) for a thumbnail: the picture at its own size with
// everything else transparent, written to `output` as a PNG. With x, y in
// 0..1 from the top left, only the subject under that point; with x < 0,
// every subject. `bounds` gets the subject's box (x0, y0, x1, y1, 0..1 from
// the top left). 1 when written; 0 with `error` said.
static int subject_cutout(const char *input, const char *output, double x, double y, double *bounds, char *error, size_t capacity) API_AVAILABLE(macos(14.0)) {
    @autoreleasepool {
        VNImageRequestHandler *handler = [[VNImageRequestHandler alloc] initWithURL:[NSURL fileURLWithPath:@(input)] options:@{}];
        VNGenerateForegroundInstanceMaskRequest *request = [VNGenerateForegroundInstanceMaskRequest new];
        NSError *problem = nil;
        if (![handler performRequests:@[request] error:&problem]) { fail(error, capacity, problem.localizedDescription ?: @"Vision couldn't look at the picture"); return 0; }
        VNInstanceMaskObservation *seen = request.results.firstObject;
        if (!seen || seen.allInstances.count == 0) { fail(error, capacity, @"Vision found no subject in the picture"); return 0; }
        // The label mask: which instance each pixel belongs to (0 is the background).
        CVPixelBufferRef labels = seen.instanceMask;
        CVPixelBufferLockBaseAddress(labels, kCVPixelBufferLock_ReadOnly);
        size_t w = CVPixelBufferGetWidth(labels), h = CVPixelBufferGetHeight(labels), row = CVPixelBufferGetBytesPerRow(labels);
        const uint8_t *base = CVPixelBufferGetBaseAddress(labels);
        NSIndexSet *which = seen.allInstances;
        if (x >= 0) {
            size_t px = (size_t)(fmin(fmax(x, 0), 1) * (w - 1)), py = (size_t)(fmin(fmax(y, 0), 1) * (h - 1));
            uint8_t label = base[py * row + px];
            if (label == 0) {
                CVPixelBufferUnlockBaseAddress(labels, kCVPixelBufferLock_ReadOnly);
                fail(error, capacity, [NSString stringWithFormat:@"No subject under that point; the picture has %lu, pick one on it or take them all", (unsigned long)seen.allInstances.count]);
                return 0;
            }
            which = [NSIndexSet indexSetWithIndex:label];
        }
        size_t left = w, top = h, right = 0, bottom = 0;
        for (size_t j = 0; j < h; j++) for (size_t i = 0; i < w; i++) {
            if (![which containsIndex:base[j * row + i]]) continue;
            if (i < left) left = i;
            if (i > right) right = i;
            if (j < top) top = j;
            if (j > bottom) bottom = j;
        }
        CVPixelBufferUnlockBaseAddress(labels, kCVPixelBufferLock_ReadOnly);
        bounds[0] = (double)left / w; bounds[1] = (double)top / h; bounds[2] = (double)(right + 1) / w; bounds[3] = (double)(bottom + 1) / h;
        CVPixelBufferRef masked = [seen generateMaskedImageOfInstances:which fromRequestHandler:handler croppedToInstancesExtent:NO error:&problem];
        if (!masked) { fail(error, capacity, problem.localizedDescription ?: @"Vision couldn't lift the subject"); return 0; }
        CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        BOOL written = [[CIContext context] writePNGRepresentationOfImage:[CIImage imageWithCVPixelBuffer:masked] toURL:[NSURL fileURLWithPath:@(output)] format:kCIFormatRGBA8 colorSpace:space options:@{} error:&problem];
        CGColorSpaceRelease(space);
        if (!written) { fail(error, capacity, problem.localizedDescription ?: @"the subject's picture couldn't be written"); return 0; }
        return 1;
    }
}

static int edit_subject_cutout_unguarded(const char *input, const char *output, double x, double y, double *bounds, char *error, size_t capacity) {
    if (@available(macOS 14.0, *)) return subject_cutout(input, output, x, y, bounds, error, capacity);
    fail(error, capacity, @"Lifting a subject out needs macOS 14 or later");
    return 0;
}
int edit_subject_cutout(const char *input, const char *output, double x, double y, double *bounds, char *error, size_t capacity) {
    @try { return edit_subject_cutout_unguarded(input, output, x, y, bounds, error, capacity); } @catch (NSException *exception) { caught(exception, "edit_subject_cutout", error, capacity); return 0; }
}

// Words in a BGRA picture (Vision's text recognition, no language correction:
// channel buttons and logos aren't sentences; the fast level, or with
// `accurate` the accurate one, see mac_media.rs `text`): one line
// per piece of text, "x0 y0 x1 y1 confidence<TAB>text" (0..1 from the top
// left), as CFData the caller releases; NULL with an error when Vision
// fails. A resource or internal failure can be tried once with a fresh request.
// The pixels are only read during the call.
// The lines Vision reads in a BGRA picture, or nil when it couldn't look.
static NSArray<VNRecognizedTextObservation *> *edit_text_read(const uint8_t *bgra, uint32_t width, uint32_t height,
                                                              size_t stride, int accurate, char *error,
                                                              size_t capacity, int *retry) {
    CVPixelBufferRef pixel = NULL;
    CVReturn status = CVPixelBufferCreateWithBytes(kCFAllocatorDefault, width, height, kCVPixelFormatType_32BGRA,
        (void *)bgra, stride, NULL, NULL, NULL, &pixel);
    if (status != kCVReturnSuccess || !pixel) {
        if (retry) *retry = status == kCVReturnAllocationFailed;
        fail(error, capacity, [NSString stringWithFormat:@"CVPixelBuffer creation failed (CVReturn %d)", status]);
        return nil;
    }
    @try {
        VNRecognizeTextRequest *request = [VNRecognizeTextRequest new];
        request.recognitionLevel = accurate ? VNRequestTextRecognitionLevelAccurate : VNRequestTextRecognitionLevelFast;
        request.usesLanguageCorrection = NO;
        VNImageRequestHandler *handler = [[VNImageRequestHandler alloc] initWithCVPixelBuffer:pixel options:@{}];
        NSError *problem = nil;
        if ([handler performRequests:@[request] error:&problem]) return request.results ?: @[];
        if (problem) {
            if (retry && [problem.domain isEqualToString:VNErrorDomain]) {
                *retry = problem.code == VNErrorOutOfMemory || problem.code == VNErrorInternalError
                    || problem.code == VNErrorOperationFailed || problem.code == VNErrorTimeout;
            }
            fail(error, capacity, [NSString stringWithFormat:@"text request failed (%@ %ld): %@",
                problem.domain, (long)problem.code, problem.localizedDescription]);
        } else {
            fail(error, capacity, @"text request failed without an NSError");
        }
        return nil;
    } @catch (NSException *exception) {
        if (retry) *retry = [exception.name isEqualToString:NSMallocException];
        fail(error, capacity, [NSString stringWithFormat:@"text request threw %@: %@",
            exception.name, exception.reason ?: @"no reason given"]);
        return nil;
    } @finally {
        CVPixelBufferRelease(pixel);
    }
}
// Lines the accurate level is sure of (it says 1 for a line it read right).
static NSUInteger edit_text_sure(NSArray<VNRecognizedTextObservation *> *lines) {
    NSUInteger sure = 0;
    for (VNRecognizedTextObservation *seen in lines) sure += [seen topCandidates:1].firstObject.confidence >= 1;
    return sure;
}
static void *edit_text_unguarded(const uint8_t *bgra, uint32_t width, uint32_t height, size_t stride,
                                int accurate, char *error, size_t capacity, int *retry) {
    @autoreleasepool {
        if (!width || !height || stride < (size_t)width * 4) {
            fail(error, capacity, @"invalid picture dimensions or stride");
            return NULL;
        }
        NSArray<VNRecognizedTextObservation *> *results =
            edit_text_read(bgra, width, height, stride, accurate, error, capacity, retry);
        if (!results) return NULL;
        // The accurate level now and then reads a plain line as nothing or upside down, unsure ("Put your hands up"
        // as "dn suez nd" at 0.3; Nov 19, 4 of 180 subtitled frames on macOS 26), where the same picture changed a
        // little reads right: a read that's empty or unsure of a line is made again in grey (BT.601 luma, the
        // letters' edges as they were), and the one sure of more lines kept (4 misses in 180 to 1, ~5% read twice).
        BOOL unsure = results.count == 0;
        for (VNRecognizedTextObservation *seen in results) unsure |= [seen topCandidates:1].firstObject.confidence < 1;
        if (accurate && unsure) {
            NSMutableData *grey = [NSMutableData dataWithLength:(size_t)width * height * 4];
            uint8_t *out = grey.mutableBytes;
            for (uint32_t y = 0; y < height; y++) {
                const uint8_t *from = bgra + y * stride;
                for (uint32_t x = 0; x < width; x++, from += 4, out += 4) {
                    uint8_t luma = (uint8_t)((from[0] * 29 + from[1] * 150 + from[2] * 77 + 128) >> 8);
                    out[0] = out[1] = out[2] = luma;
                    out[3] = 255;
                }
            }
            NSArray<VNRecognizedTextObservation *> *again =
                edit_text_read(grey.bytes, width, height, (size_t)width * 4, accurate, NULL, 0, NULL);
            if (again && edit_text_sure(again) > edit_text_sure(results)) results = again;
        }
        NSMutableString *lines = [NSMutableString string];
        for (VNRecognizedTextObservation *seen in results) {
            VNRecognizedText *best = [[seen topCandidates:1] firstObject];
            if (!best) continue;
            NSString *text = [[best.string componentsSeparatedByCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet]
                componentsJoinedByString:@" "];
            CGRect box = seen.boundingBox;  // 0..1, origin at the bottom left
            [lines appendFormat:@"%.4f %.4f %.4f %.4f %.3f\t%@\n", box.origin.x, 1.0 - (box.origin.y + box.size.height),
                box.origin.x + box.size.width, 1.0 - box.origin.y, best.confidence, text];
        }
        NSData *encoded = [lines dataUsingEncoding:NSUTF8StringEncoding];
        if (!encoded) fail(error, capacity, @"could not encode the recognized text as UTF-8");
        return (void *)CFBridgingRetain(encoded);
    }
}
void *edit_text(const uint8_t *bgra, uint32_t width, uint32_t height, size_t stride, int accurate,
                char *error, size_t capacity, int *retry) {
    *retry = 0;
    @try {
        return edit_text_unguarded(bgra, width, height, stride, accurate, error, capacity, retry);
    } @catch (NSException *exception) {
        *retry = [exception.name isEqualToString:NSMallocException];
        fail(error, capacity, [NSString stringWithFormat:@"text recognition threw %@: %@",
            exception.name, exception.reason ?: @"no reason given"]);
        return NULL;
    }
}

// High-quality resample of a 4-channel 8-bit picture (any channel order).
int edit_scale(const uint8_t *source, uint32_t sw, uint32_t sh, size_t sstride,
               uint8_t *dest, uint32_t dw, uint32_t dh, size_t dstride) {
    vImage_Buffer from = {(void *)source, sh, sw, sstride};
    vImage_Buffer to = {dest, dh, dw, dstride};
    return vImageScale_ARGB8888(&from, &to, NULL, kvImageHighQualityResampling) == kvImageNoError;
}

@interface EditReader : NSObject
@property AVURLAsset *asset;
@property AVAssetTrack *track;
@property AVAssetReader *reader;
@property AVAssetReaderTrackOutput *output;
@property(nonatomic) CMSampleBufferRef held;
@property(nonatomic) CMSampleBufferRef next;
// The sample last copied out, kept to tell an unchanged picture (slowed clips).
@property(nonatomic) CMSampleBufferRef shown;
@property double requested;
@property CMTime lastDecoded;
@property unsigned duplicateSamples;
@property BOOL ptsStuck;
// Read once at open: property reads can load synchronously from the file.
@property double step;
@property double end;
@property uint32_t width;
@property uint32_t height;
@property BOOL planar;
@property unsigned rotation;
@property NSMutableData *rotated;
// The track's empty edits (movie seconds): AVFoundation fills each with a
// made-up black picture (alpha 0) that no frame of the source shows. FFmpeg
// writes one at the start of a file whose first picture isn't at 0, as our
// slowed clips' renders are, so a clip from 0 opened on a black frame.
@property NSArray<NSValue *> *gaps;
// Where the track's first picture is shown (movie seconds): its first edit with media.
@property double start;
@end

@implementation EditReader
- (void)dealloc {
    [_reader cancelReading];
    if (_held) CFRelease(_held);
    if (_next) CFRelease(_next);
    if (_shown) CFRelease(_shown);
}
- (BOOL)restart:(double)time error:(NSError **)error {
    [_reader cancelReading];
    if (_held) CFRelease(_held);
    if (_next) CFRelease(_next);
    _held = NULL;
    _next = NULL;
    _lastDecoded = kCMTimeInvalid;
    _duplicateSamples = 0;
    _ptsStuck = NO;
    _reader = [[AVAssetReader alloc] initWithAsset:_asset error:error];
    if (!_reader) return NO;
    // Decode at the required size, avoiding a 4K copy for a 1080p export.
    // For native-size non-rotated BT.709 4:2:0 sources (`planar`), ask VideoToolbox
    // for its native 420v (NV12) output so there is no YUV->BGRA conversion and
    // unmodified export frames can bypass Metal compositing altogether.
    BOOL quarter = _rotation % 2;
    OSType format = _planar ? kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange : kCVPixelFormatType_32BGRA;
    NSDictionary *settings = @{
        (id)kCVPixelBufferPixelFormatTypeKey: @(format),
        (id)kCVPixelBufferWidthKey: @(quarter ? _height : _width),
        (id)kCVPixelBufferHeightKey: @(quarter ? _width : _height),
        (id)kCVPixelBufferIOSurfacePropertiesKey: @{}
    };
    _output = [[AVAssetReaderTrackOutput alloc] initWithTrack:_track outputSettings:settings];
    _output.alwaysCopiesSampleData = NO;
    if (![_reader canAddOutput:_output]) return NO;
    [_reader addOutput:_output];
    // The video track's own end, not the asset's (a longer sound track would
    // make the range start after the last picture and the read fail).
    CMTime start = CMTimeMakeWithSeconds(MIN(MAX(0, time), MAX(0, _end - _step)), 600000);
    if (start.value > 0) {
        // AVAssetReader clips a picture spanning the range start and gives it
        // the range's timestamp. Start on a sample boundary so a VFR picture
        // keeps its PTS when choosing the nearest frame or crossing an excerpt.
        AVSampleCursor *cursor = [_track makeSampleCursorWithPresentationTimeStamp:start];
        if (cursor) {
            CMTime pts = cursor.presentationTimeStamp;
            start = CMTIME_IS_NUMERIC(pts) && CMTimeCompare(pts, start) <= 0
                ? CMTimeMaximum(pts, kCMTimeZero) : kCMTimeZero;
        }
    }
    _reader.timeRange = CMTimeRangeFromTimeToTime(start, CMTimeMakeWithSeconds(_end, 600000));
    return [_reader startReading];
}
// Whether a picture at `time` is an empty edit's filler. The filler starts the
// edit; the source's own next picture may land a hair before the edit's end
// (timescale rounding), so only the edit's first part counts.
- (BOOL)inGap:(double)time {
    for (NSValue *value in _gaps) {
        CMTimeRange gap = value.CMTimeRangeValue;
        double start = CMTimeGetSeconds(gap.start);
        double length = CMTimeGetSeconds(gap.duration);
        if (time >= start - 0.000001 && time < start + length - MIN(_step, length) * 0.5) return YES;
    }
    return NO;
}
// The next sample with a picture: marker and empty samples, and empty edits'
// filler, are skipped.
- (CMSampleBufferRef)copyNextPicture {
    if (_ptsStuck) return NULL;
    // Stop between reads. A call already inside AVFoundation must return itself.
    while (!edit_export_cancelled()) {
        CMSampleBufferRef sample = [_output copyNextSampleBuffer];
        if (!sample) return NULL;
        CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
        if (CMSampleBufferGetImageBuffer(sample) && CMTIME_IS_NUMERIC(pts) && ![self inGap:CMTimeGetSeconds(pts)]) {
            if (!CMTIME_IS_VALID(_lastDecoded) || CMTimeCompare(pts, _lastDecoded) > 0) {
                _lastDecoded = pts;
                _duplicateSamples = 0;
            } else if (++_duplicateSamples >= 8) {
                // A wedged decoder can keep returning the same sample and
                // never leave the loop that reads up to the target time.
                _ptsStuck = YES;
                CFRelease(sample);
                return NULL;
            }
            return sample;
        }
        CFRelease(sample);
    }
    return NULL;
}
@end

static void *edit_reader_open_unguarded(const char *path, uint32_t width, uint32_t height, int planar,
                       char *error, size_t capacity) {
    @autoreleasepool {
        EditReader *r = [EditReader new];
        r.asset = [AVURLAsset URLAssetWithURL:[NSURL fileURLWithPath:@(path)] options:nil];
        r.track = [r.asset tracksWithMediaType:AVMediaTypeVideo].firstObject;
        if (!r.track) { fail(error, capacity, @"No native video track"); return NULL; }
        r.width = width;
        r.height = height;
        r.planar = planar != 0;
        r.requested = -1;
        r.step = 1.0 / MAX(1, r.track.nominalFrameRate);
        CMTimeRange range = r.track.timeRange;
        double end = CMTIMERANGE_IS_VALID(range) && CMTIME_IS_NUMERIC(range.duration)
            ? CMTimeGetSeconds(CMTimeRangeGetEnd(range)) : CMTimeGetSeconds(r.asset.duration);
        if (!isfinite(end) || end <= 0) { fail(error, capacity, @"Native track has no finite duration"); return NULL; }
        r.end = end;
        NSMutableArray<NSValue *> *gaps = [NSMutableArray array];
        r.start = -1;
        for (AVAssetTrackSegment *segment in r.track.segments) {
            if (segment.empty) [gaps addObject:[NSValue valueWithCMTimeRange:segment.timeMapping.target]];
            else if (r.start < 0) r.start = CMTimeGetSeconds(segment.timeMapping.target.start);
        }
        r.gaps = gaps;
        CGAffineTransform t = r.track.preferredTransform;
        double angle = atan2(t.b, t.a);
        // vImage's positive rotation is counterclockwise; track transforms use y down.
        r.rotation = ((int)llround(-angle / M_PI_2) + 4) % 4;
        if (t.a * t.d - t.b * t.c < 0) {
            fail(error, capacity, @"Mirrored track requires the compatibility decoder");
            return NULL;
        }
        if (r.planar && (r.rotation != 0 || (width & 1) != 0 || (height & 1) != 0)) {
            fail(error, capacity, @"Rotated or odd-sized track requires BGRA");
            return NULL;
        }
        return (__bridge_retained void *)r;
    }
}
void *edit_reader_open(const char *path, uint32_t width, uint32_t height, int planar,
                       char *error, size_t capacity) {
    @try { return edit_reader_open_unguarded(path, width, height, planar, error, capacity); } @catch (NSException *exception) { caught(exception, "edit_reader_open", error, capacity); return NULL; }
}

// Copies the frame nearest `time` into `out` (planar 4:2:0, BGRA, or RGBA with `rgba`).
// Returns 1, or 2 without copying when `if_changed` and it is the picture the
// last call copied, 0 on failure or -1 when incoming PTS are stuck.
static int edit_reader_frame_unguarded(void *handle, double time, uint8_t *out, size_t length, int rgba,
                      int if_changed, int restart, double *pts, int *awaiting, char *error, size_t capacity) {
    @autoreleasepool {
        EditReader *r = (__bridge EditReader *)handle;
        size_t expected = r.planar
            ? (size_t)r.width * r.height * 3 / 2
            : (size_t)r.width * r.height * 4;
        if (length != expected) {
            fail(error, capacity, [NSString stringWithFormat:@"Frame buffer of %zu bytes doesn't fit the %ux%u reader",
                                   length, r.width, r.height]);
            return 0;
        }
        if (!isfinite(time)) { fail(error, capacity, @"Frame time is not a number"); return 0; }
        NSError *problem = nil;
        double step = r.step;
        // An over-trimmed clip holds its last picture.
        time = MIN(MAX(0, time), MAX(0, r.end - step * 0.5));
        if (restart || !r.reader || time < r.requested - 0.000001 || time - r.requested > 2) {
            // Start a little before the target to have the frame covering it.
            if (![r restart:time - step error:&problem]) {
                fail(error, capacity, problem.localizedDescription ?: r.reader.error.localizedDescription ?: @"Native reader would not start");
                return 0;
            }
        }
        r.requested = time;
        if (!r.held) r.held = [r copyNextPicture];
        if (!r.next) r.next = [r copyNextPicture];
        // At the edit's start, a picture less than half a frame after the one held takes its place:
        // a file FFmpeg cut a hair before a keyframe keeps the frames from the
        // keyframe before, marked to discard, and AVFoundation hands the last
        // of them out at the edit's start, the file's own first picture just
        // after it (Nov 10: a long preview's piece opened on the frame before).
        while (r.held && r.next &&
               fabs(CMTimeGetSeconds(CMSampleBufferGetPresentationTimeStamp(r.held)) - r.start) < 0.000001 &&
               CMTimeGetSeconds(CMSampleBufferGetPresentationTimeStamp(r.next)) - r.start < step * 0.5) {
            CFRelease(r.held);
            r.held = r.next;
            r.next = [r copyNextPicture];
        }
        while (r.next && CMTimeGetSeconds(CMSampleBufferGetPresentationTimeStamp(r.next)) <= time + 0.000001) {
            if (r.held) CFRelease(r.held);
            r.held = r.next;
            r.next = [r copyNextPicture];
        }
        if (r.ptsStuck) return -1;
        if (export_cancelled(error, capacity)) return 0;
        AVAssetReaderStatus status = r.reader.status;
        if (!r.held || status == AVAssetReaderStatusFailed || status == AVAssetReaderStatusCancelled) {
            fail(error, capacity, r.reader.error.localizedDescription ?: @"No native frame at this time");
            return 0;
        }
        // Choose the nearest picture by source PTS, preferring the later one on a tie.
        CMSampleBufferRef chosen = r.held;
        if (r.next && at_or_after_midpoint(time, CMSampleBufferGetPresentationTimeStamp(r.held),
                                               CMSampleBufferGetPresentationTimeStamp(r.next))) {
            chosen = r.next;
        }
        *pts = CMTimeGetSeconds(CMSampleBufferGetPresentationTimeStamp(chosen));
        // A future sample (including across a VFR gap) and the genuine
        // end of a track both explain why the same picture is held.
        *awaiting = !r.next && status == AVAssetReaderStatusReading;
        if (if_changed && chosen == r.shown) return 2;
        CVPixelBufferRef pixel = CMSampleBufferGetImageBuffer(chosen);
        if (!pixel || CVPixelBufferLockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
            fail(error, capacity, @"Cannot lock decoded pixel buffer"); return 0;
        }
        if (r.planar) {
            OSType fmt = CVPixelBufferGetPixelFormatType(pixel);
            size_t w = r.width, h = r.height;
            if (fmt != kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange ||
                CVPixelBufferGetPlaneCount(pixel) < 2 ||
                CVPixelBufferGetWidthOfPlane(pixel, 0) != w ||
                CVPixelBufferGetHeightOfPlane(pixel, 0) != h ||
                CVPixelBufferGetWidthOfPlane(pixel, 1) != w / 2 ||
                CVPixelBufferGetHeightOfPlane(pixel, 1) != h / 2) {
                CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
                fail(error, capacity, @"Decoded planar pixel buffer geometry mismatch");
                return 0;
            }
            const uint8_t *y_src = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pixel, 0);
            size_t y_stride = CVPixelBufferGetBytesPerRowOfPlane(pixel, 0);
            const uint8_t *uv_src = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pixel, 1);
            size_t uv_stride = CVPixelBufferGetBytesPerRowOfPlane(pixel, 1);
            if (!y_src || !uv_src || y_stride < w || uv_stride < w) {
                CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
                fail(error, capacity, @"Cannot read the decoded planar pixel buffer");
                return 0;
            }
            for (size_t row = 0; row < h; row++) {
                memcpy(out + row * w, y_src + row * y_stride, w);
            }
            size_t cw = w / 2, ch = h / 2;
            uint8_t *u_dst = out + w * h;
            uint8_t *v_dst = u_dst + cw * ch;
            for (size_t row = 0; row < ch; row++) {
                const uint8_t *pairs = uv_src + row * uv_stride;
                uint8_t *u_row = u_dst + row * cw;
                uint8_t *v_row = v_dst + row * cw;
                for (size_t i = 0; i < cw; i++) {
                    u_row[i] = pairs[2 * i];
                    v_row[i] = pairs[2 * i + 1];
                }
            }
            CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
            if (r.shown != chosen) {
                if (r.shown) CFRelease(r.shown);
                r.shown = (CMSampleBufferRef)CFRetain(chosen);
            }
            return 1;
        }
        vImage_Buffer source = {CVPixelBufferGetBaseAddress(pixel), CVPixelBufferGetHeight(pixel),
            CVPixelBufferGetWidth(pixel), CVPixelBufferGetBytesPerRow(pixel)};
        vImage_Buffer dest = {out, r.height, r.width, r.width * 4};
        vImage_Error result = kvImageNoError;
        if (r.rotation) {
            size_t w = r.rotation % 2 ? source.height : source.width;
            size_t h = r.rotation % 2 ? source.width : source.height;
            const uint8_t black[4] = {0, 0, 0, 255};
            if (w == r.width && h == r.height) {
                result = vImageRotate90_ARGB8888(&source, &dest, r.rotation, black, kvImageNoFlags);
            } else {
                if (r.rotated.length != w * h * 4) r.rotated = [NSMutableData dataWithLength:w * h * 4];
                vImage_Buffer rotated = {r.rotated.mutableBytes, h, w, w * 4};
                result = vImageRotate90_ARGB8888(&source, &rotated, r.rotation, black, kvImageNoFlags);
                if (result == kvImageNoError) result = vImageScale_ARGB8888(&rotated, &dest, NULL, kvImageNoFlags);
            }
        } else if (source.width == r.width && source.height == r.height) {
            // The decoder already scaled: one copy, dropping any row padding.
            for (size_t y = 0; y < r.height; y++) {
                memcpy((uint8_t *)out + y * dest.rowBytes, (uint8_t *)source.data + y * source.rowBytes, r.width * 4);
            }
        } else {
            result = vImageScale_ARGB8888(&source, &dest, NULL, kvImageNoFlags);
        }
        const uint8_t channels[4] = {2, 1, 0, 3};
        if (rgba && result == kvImageNoError) result = vImagePermuteChannels_ARGB8888(&dest, &dest, channels, kvImageNoFlags);
        CVPixelBufferUnlockBaseAddress(pixel, kCVPixelBufferLock_ReadOnly);
        if (result != kvImageNoError) { fail(error, capacity, @"Native pixel conversion failed"); return 0; }
        if (r.shown != chosen) {
            if (r.shown) CFRelease(r.shown);
            r.shown = (CMSampleBufferRef)CFRetain(chosen);
        }
        return 1;
    }
}
int edit_reader_frame(void *handle, double time, uint8_t *out, size_t length, int rgba,
                      int if_changed, int restart, double *pts, int *awaiting, char *error, size_t capacity) {
    @try { return edit_reader_frame_unguarded(handle, time, out, length, rgba, if_changed, restart, pts, awaiting, error, capacity); } @catch (NSException *exception) { caught(exception, "edit_reader_frame", error, capacity); return 0; }
}

// Where the video track's pictures end (seconds), and one frame's length:
// asked past `end`, the reader holds its last picture.
static void edit_reader_span_unguarded(void *handle, double *end, double *step) {
    @autoreleasepool {
        EditReader *r = (__bridge EditReader *)handle;
        *end = r.end;
        *step = r.step;
    }
}
void edit_reader_span(void *handle, double *end, double *step) {
    @try { edit_reader_span_unguarded(handle, end, step); } @catch (NSException *exception) { caught(exception, "edit_reader_span", NULL, 0); }
}

static void edit_reader_close_unguarded(void *handle) {
    @autoreleasepool { EditReader *r = (__bridge_transfer EditReader *)handle; (void)r; }
}
void edit_reader_close(void *handle) {
    @try { edit_reader_close_unguarded(handle); } @catch (NSException *exception) { caught(exception, "edit_reader_close", NULL, 0); }
}

// ---------------------------------------------------------------------------
// Sound: one stretch of a file's first sound track as 48 kHz stereo float.

@interface EditSound : NSObject
@property AVURLAsset *asset;
@property AVAssetTrack *track;
@property BOOL primeAAC;
@end
@implementation EditSound
@end

@interface EditSoundReader : NSObject
@property AVAssetReader *reader;
@property AVAssetReaderTrackOutput *output;
@property(nonatomic) CMSampleBufferRef sample;
@property size_t offset;
@property double start;
// Frames of silence still owed before the first sample (a stream starting late).
@property size_t lead;
// Frames decoded before the stretch's first sample, still to drop.
@property size_t skip;
@property BOOL started;
@end
@implementation EditSoundReader
- (void)dealloc {
    [_reader cancelReading];
    if (_sample) CFRelease(_sample);
}
@end

// A file's sound, opened once and shared by the readers of its stretches.
static void *edit_sound_open_unguarded(const char *path, char *error, size_t capacity) {
    @autoreleasepool {
        EditSound *s = [EditSound new];
        s.asset = [AVURLAsset URLAssetWithURL:[NSURL fileURLWithPath:@(path)] options:nil];
        s.track = [s.asset tracksWithMediaType:AVMediaTypeAudio].firstObject;
        if (!s.track) { fail(error, capacity, @"No native sound track"); return NULL; }
        // More than two channels need a real downmix: the compatibility decoder's.
        for (id description in s.track.formatDescriptions) {
            const AudioStreamBasicDescription *format =
                CMAudioFormatDescriptionGetStreamBasicDescription((__bridge CMAudioFormatDescriptionRef)description);
            if (!format || format->mChannelsPerFrame > 2) {
                fail(error, capacity, @"Sound has more than two channels"); return NULL;
            }
            if (format->mFormatID == kAudioFormatMPEG4AAC && format->mSampleRate == 44100) {
                s.primeAAC = YES;
            }
        }
        return (__bridge_retained void *)s;
    }
}
void *edit_sound_open(const char *path, char *error, size_t capacity) {
    @try { return edit_sound_open_unguarded(path, error, capacity); } @catch (NSException *exception) { caught(exception, "edit_sound_open", error, capacity); return NULL; }
}

static void edit_sound_close_unguarded(void *handle) {
    @autoreleasepool { EditSound *s = (__bridge_transfer EditSound *)handle; (void)s; }
}
void edit_sound_close(void *handle) {
    @try { edit_sound_close_unguarded(handle); } @catch (NSException *exception) { caught(exception, "edit_sound_close", NULL, 0); }
}

static void *edit_sound_reader_open_unguarded(void *sound, double start, double duration, char *error, size_t capacity) {
    @autoreleasepool {
        EditSound *s = (__bridge EditSound *)sound;
        NSError *problem = nil;
        EditSoundReader *r = [EditSoundReader new];
        r.reader = [[AVAssetReader alloc] initWithAsset:s.asset error:&problem];
        if (!r.reader) { fail(error, capacity, problem.localizedDescription ?: @"Native sound reader unavailable"); return NULL; }
        r.output = [[AVAssetReaderTrackOutput alloc] initWithTrack:s.track outputSettings:@{
            AVFormatIDKey: @(kAudioFormatLinearPCM), AVSampleRateKey: @48000, AVNumberOfChannelsKey: @2,
            AVLinearPCMBitDepthKey: @32, AVLinearPCMIsFloatKey: @YES, AVLinearPCMIsNonInterleaved: @NO,
            AVLinearPCMIsBigEndianKey: @NO}];
        r.output.alwaysCopiesSampleData = NO;
        if (![r.reader canAddOutput:r.output]) { fail(error, capacity, @"Native sound output unavailable"); return NULL; }
        [r.reader addOutput:r.output];
        start = MAX(0, start);
        r.start = start;
        CMTime from = CMTimeMakeWithSeconds(start, 48000);
        CMTime length = CMTimeMakeWithSeconds(MAX(0, duration) + 0.05, 48000);
        if (s.primeAAC && CMTIME_IS_NUMERIC(from)) {
            // Seeking straight into 44.1 kHz AAC can silence the first samples
            // and briefly drop the voice again about 43 ms in. Warm the resampler
            // for 100 ms, starting on a 10 ms boundary (441 input / 480 output
            // frames). The first buffer's PTS below trims back to the exact cut.
            CMTime seek = CMTimeMake(MAX(0, from.value - 4800) / 480 * 480, 48000);
            length = CMTimeAdd(length, CMTimeSubtract(from, seek));
            from = seek;
        }
        r.reader.timeRange = CMTimeRangeMake(from, length);
        if (![r.reader startReading]) {
            fail(error, capacity, r.reader.error.localizedDescription ?: @"Native sound reader would not start"); return NULL;
        }
        return (__bridge_retained void *)r;
    }
}
void *edit_sound_reader_open(void *sound, double start, double duration, char *error, size_t capacity) {
    @try { return edit_sound_reader_open_unguarded(sound, start, duration, error, capacity); } @catch (NSException *exception) { caught(exception, "edit_sound_reader_open", error, capacity); return NULL; }
}

// Fills up to `frames` stereo frames from where the last call stopped; sets
// `written` (fewer at the end of the file). Returns 0 on failure.
static int edit_sound_read_unguarded(void *handle, float *out, size_t frames, size_t *written, char *error, size_t capacity) {
    @autoreleasepool {
        EditSoundReader *r = (__bridge EditSoundReader *)handle;
        size_t done = 0;
        while (done < frames) {
            if (export_cancelled(error, capacity)) return 0;
            if (r.lead) {
                size_t n = MIN(r.lead, frames - done);
                memset(out + done * 2, 0, n * 2 * sizeof(float));
                done += n; r.lead -= n;
                continue;
            }
            if (!r.sample) {
                CMSampleBufferRef next = [r.output copyNextSampleBuffer];
                if (!next) {
                    if (r.reader.status == AVAssetReaderStatusFailed) {
                        fail(error, capacity, r.reader.error.localizedDescription ?: @"Native sound decoding failed"); return 0;
                    }
                    break;
                }
                if (CMSampleBufferGetNumSamples(next) == 0) { CFRelease(next); continue; }
                r.sample = next;
                r.offset = 0;
                if (!r.started) {
                    // Cut to the exact first sample: a decoder starts at its packet.
                    r.started = YES;
                    double pts = CMTimeGetSeconds(CMSampleBufferGetPresentationTimeStamp(next));
                    long shift = isfinite(pts) ? lround((pts - r.start) * 48000.0) : 0;
                    if (shift > 0) r.lead = (size_t)shift;
                    else r.skip = (size_t)(-shift);
                    if (r.lead) continue;
                }
            }
            CMBlockBufferRef block = CMSampleBufferGetDataBuffer(r.sample);
            size_t count = (size_t)CMSampleBufferGetNumSamples(r.sample);
            if (r.skip) {
                size_t dropped = MIN(r.skip, count - MIN(count, r.offset));
                r.offset += dropped; r.skip -= dropped;
            }
            size_t available = count > r.offset ? count - r.offset : 0;
            size_t n = MIN(available, frames - done);
            if (n && (!block || CMBlockBufferCopyDataBytes(block, r.offset * 2 * sizeof(float), n * 2 * sizeof(float), out + done * 2) != kCMBlockBufferNoErr)) {
                fail(error, capacity, @"Cannot read decoded sound"); return 0;
            }
            done += n;
            r.offset += n;
            if (r.offset >= count) { CFRelease(r.sample); r.sample = NULL; }
        }
        *written = done;
        return 1;
    }
}
int edit_sound_read(void *handle, float *out, size_t frames, size_t *written, char *error, size_t capacity) {
    @try { return edit_sound_read_unguarded(handle, out, frames, written, error, capacity); } @catch (NSException *exception) { caught(exception, "edit_sound_read", error, capacity); return 0; }
}

static void edit_sound_reader_close_unguarded(void *handle) {
    @autoreleasepool { EditSoundReader *r = (__bridge_transfer EditSoundReader *)handle; (void)r; }
}
void edit_sound_reader_close(void *handle) {
    @try { edit_sound_reader_close_unguarded(handle); } @catch (NSException *exception) { caught(exception, "edit_sound_reader_close", NULL, 0); }
}

// ---------------------------------------------------------------------------
// Speaker: the player's sound out (crates/edit-engine/src/player.rs). The
// mixer writes 48 kHz stereo float into a ring; CoreAudio's thread pulls it
// through an AVAudioSourceNode, and the frames it has played are the player's
// clock: the picture follows them. Short of sound (the mixer behind), it
// plays silence and the clock holds, so picture and sound never drift apart.

typedef struct {
    float *ring;              // interleaved stereo
    size_t capacity;          // frames
    _Atomic uint64_t written; // frames written in all
    _Atomic uint64_t played;  // frames played in all
    _Atomic uint64_t starved; // render calls that found less than they needed while running
    _Atomic int running;      // off: silence, the clock held
} EditRing;

@interface EditSpeaker : NSObject
@property AVAudioEngine *engine;
@property AVAudioSourceNode *node;
@property(nonatomic) EditRing *ring;
@property id observer;
@end

@implementation EditSpeaker
- (void)dealloc {
    if (_observer) [[NSNotificationCenter defaultCenter] removeObserver:_observer];
    [_engine stop];
    if (_ring) { free(_ring->ring); free(_ring); }
}
@end

// Starts the speaker's engine again after its configuration changed; tried again in half a second, up to 8 times, while it won't.
static void edit_speaker_restart(__weak EditSpeaker *weak, int attempt) {
    EditSpeaker *strong = weak;
    if (!strong || strong.engine.isRunning) return;
    NSError *problem = nil;
    if ([strong.engine startAndReturnError:&problem] || attempt >= 8) return;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(0.5 * NSEC_PER_SEC)), dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        edit_speaker_restart(weak, attempt + 1);
    });
}

// Whether the speaker's engine runs (an output device change or a wake can leave it stopped).
int edit_speaker_running(void *handle) {
    @autoreleasepool {
        EditSpeaker *s = (__bridge EditSpeaker *)handle;
        return s.engine.isRunning ? 1 : 0;
    }
}

void *edit_speaker_open(size_t capacity, char *error, size_t error_capacity) {
    @autoreleasepool {
        EditRing *ring = calloc(1, sizeof(EditRing));
        if (!ring) { fail(error, error_capacity, @"No memory for the speaker"); return NULL; }
        ring->capacity = capacity < 4800 ? 4800 : capacity;
        ring->ring = calloc(ring->capacity * 2, sizeof(float));
        if (!ring->ring) { free(ring); fail(error, error_capacity, @"No memory for the speaker"); return NULL; }
        EditSpeaker *s = [EditSpeaker new];
        s.ring = ring;
        s.engine = [AVAudioEngine new];
        AVAudioFormat *format = [[AVAudioFormat alloc] initStandardFormatWithSampleRate:48000 channels:2];
        s.node = [[AVAudioSourceNode alloc] initWithFormat:format renderBlock:^OSStatus(BOOL *isSilence, const AudioTimeStamp *timestamp, AVAudioFrameCount frameCount, AudioBufferList *output) {
            (void)timestamp;
            float *left = output->mBuffers[0].mData;
            float *right = output->mNumberBuffers > 1 ? output->mBuffers[1].mData : NULL;
            uint64_t played = atomic_load(&ring->played);
            uint64_t written = atomic_load(&ring->written);
            // Saturated: a flush (written = played) racing a render that adds to played leaves played past written
            // for a moment, and the difference read as a huge "have" played stale samples on and on (the Nov 21 audit, P1).
            uint64_t have = atomic_load(&ring->running) && written > played ? written - played : 0;
            size_t n = have < frameCount ? (size_t)have : frameCount;
            for (size_t i = 0; i < n; i++) {
                size_t at = (size_t)((played + i) % ring->capacity) * 2;
                left[i] = ring->ring[at];
                if (right) right[i] = ring->ring[at + 1];
            }
            for (size_t i = n; i < frameCount; i++) { left[i] = 0; if (right) right[i] = 0; }
            if (n < frameCount && atomic_load(&ring->running)) atomic_fetch_add(&ring->starved, 1);
            if (n) atomic_fetch_add(&ring->played, n);
            *isSilence = n == 0;
            return noErr;
        }];
        [s.engine attachNode:s.node];
        [s.engine connect:s.node to:s.engine.mainMixerNode format:format];
        NSError *problem = nil;
        if (![s.engine startAndReturnError:&problem]) {
            fail(error, error_capacity, problem.localizedDescription ?: @"The speaker would not start");
            return NULL;
        }
        // The output device changed (headphones plugged in, a wake): the engine stops, and is started again here, tried
        // again every half second a few times when the new device isn't ready yet. Its start was tried once with its
        // answer ignored, and an engine left down never moved the player's clock (the Nov 21 audit, P2): the player
        // now also sees it (`edit_speaker_running`) and opens a new speaker.
        __weak EditSpeaker *weak = s;
        s.observer = [[NSNotificationCenter defaultCenter] addObserverForName:AVAudioEngineConfigurationChangeNotification object:s.engine queue:nil usingBlock:^(NSNotification *note) {
            (void)note;
            edit_speaker_restart(weak, 0);
        }];
        return (__bridge_retained void *)s;
    }
}

// Writes as many of `frames` (interleaved stereo) as fit; returns how many did.
size_t edit_speaker_write(void *handle, const float *samples, size_t frames) {
    EditSpeaker *s = (__bridge EditSpeaker *)handle;
    EditRing *ring = s.ring;
    uint64_t written = atomic_load(&ring->written);
    uint64_t played = atomic_load(&ring->played);
    uint64_t used = written > played ? written - played : 0;
    uint64_t room = ring->capacity > used ? ring->capacity - used : 0;
    size_t n = frames < room ? frames : (size_t)room;
    for (size_t i = 0; i < n; i++) {
        size_t at = (size_t)((written + i) % ring->capacity) * 2;
        ring->ring[at] = samples[i * 2];
        ring->ring[at + 1] = samples[i * 2 + 1];
    }
    atomic_fetch_add(&ring->written, n);
    return n;
}

// Sound comes out (on) or silence while the clock holds (off).
void edit_speaker_run(void *handle, int on) {
    EditSpeaker *s = (__bridge EditSpeaker *)handle;
    atomic_store(&s.ring->running, on ? 1 : 0);
}

// Drops what's buffered (a seek): stopped first, so the output isn't reading it.
void edit_speaker_flush(void *handle) {
    EditSpeaker *s = (__bridge EditSpeaker *)handle;
    atomic_store(&s.ring->running, 0);
    atomic_store(&s.ring->written, atomic_load(&s.ring->played));
    atomic_store(&s.ring->starved, 0);
}

// The speed changed while playing: what's buffered beyond the next `frames` is dropped, to be
// mixed again at the new speed, and the sound goes on playing meanwhile. The last 5 ms kept fade
// out, where the new sound joins. Returns the frames written in all now: where the next write lands.
uint64_t edit_speaker_keep(void *handle, size_t frames) {
    EditSpeaker *s = (__bridge EditSpeaker *)handle;
    EditRing *ring = s.ring;
    uint64_t written = atomic_load(&ring->written);
    uint64_t end = atomic_load(&ring->played) + frames;
    // Less than that buffered: all of it stays. The output is far behind what's touched below
    // (the caller keeps a tenth of a second or more).
    if (end >= written) return written;
    size_t fade = frames < 240 ? frames : 240;
    for (size_t i = 0; i < fade; i++) {
        size_t at = (size_t)((end - 1 - i) % ring->capacity) * 2;
        float gain = (float)i / (float)fade;
        ring->ring[at] *= gain;
        ring->ring[at + 1] *= gain;
    }
    atomic_store(&ring->written, end);
    return end;
}

// How loud it plays, 0 to 1: the engine's own mixer, after the ring, so it's heard at once.
void edit_speaker_volume(void *handle, float level) {
    @autoreleasepool {
        EditSpeaker *s = (__bridge EditSpeaker *)handle;
        s.engine.mainMixerNode.outputVolume = level < 0 ? 0 : level > 1 ? 1 : level;
    }
}

// Frames played in all, frames buffered and not yet played, and render calls that ran short.
void edit_speaker_state(void *handle, uint64_t *played, uint64_t *buffered, uint64_t *starved) {
    EditSpeaker *s = (__bridge EditSpeaker *)handle;
    uint64_t done = atomic_load(&s.ring->played);
    *played = done;
    uint64_t written = atomic_load(&s.ring->written);
    *buffered = written > done ? written - done : 0;
    *starved = atomic_load(&s.ring->starved);
}

// Seconds between a frame leaving the ring and the speaker.
double edit_speaker_latency(void *handle) {
    @autoreleasepool {
        EditSpeaker *s = (__bridge EditSpeaker *)handle;
        return s.engine.outputNode.presentationLatency;
    }
}

void edit_speaker_close(void *handle) {
    @autoreleasepool { EditSpeaker *s = (__bridge_transfer EditSpeaker *)handle; (void)s; }
}

// AAC in an .m4a through AudioToolbox, from 48 kHz stereo float.
@interface EditSoundWriter : NSObject
@property AVAssetWriter *writer;
@property AVAssetWriterInput *input;
@property(nonatomic) CMAudioFormatDescriptionRef format;
@property int64_t written;
@end
@implementation EditSoundWriter
- (void)dealloc {
    if (_writer.status == AVAssetWriterStatusWriting) [_writer cancelWriting];
    if (_format) CFRelease(_format);
}
@end

static void *edit_sound_writer_open_unguarded(const char *path, uint32_t bitrate, char *error, size_t capacity) {
    @autoreleasepool {
        EditSoundWriter *w = [EditSoundWriter new];
        NSError *problem = nil;
        NSURL *url = [NSURL fileURLWithPath:@(path)];
        [[NSFileManager defaultManager] removeItemAtURL:url error:nil];
        w.writer = [[AVAssetWriter alloc] initWithURL:url fileType:AVFileTypeAppleM4A error:&problem];
        if (!w.writer) { fail(error, capacity, problem.localizedDescription ?: @"Native sound encoder unavailable"); return NULL; }
        AudioChannelLayout layout = {0};
        layout.mChannelLayoutTag = kAudioChannelLayoutTag_Stereo;
        w.input = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeAudio outputSettings:@{
            AVFormatIDKey: @(kAudioFormatMPEG4AAC), AVSampleRateKey: @48000, AVNumberOfChannelsKey: @2,
            AVEncoderBitRateKey: @(bitrate),
            AVChannelLayoutKey: [NSData dataWithBytes:&layout length:sizeof(layout)]}];
        w.input.expectsMediaDataInRealTime = NO;
        if (![w.writer canAddInput:w.input]) { fail(error, capacity, @"Native sound encoder unavailable"); return NULL; }
        [w.writer addInput:w.input];
        AudioStreamBasicDescription pcm = {0};
        pcm.mSampleRate = 48000;
        pcm.mFormatID = kAudioFormatLinearPCM;
        pcm.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked;
        pcm.mBytesPerPacket = 8; pcm.mFramesPerPacket = 1; pcm.mBytesPerFrame = 8;
        pcm.mChannelsPerFrame = 2; pcm.mBitsPerChannel = 32;
        CMAudioFormatDescriptionRef format = NULL;
        if (CMAudioFormatDescriptionCreate(NULL, &pcm, sizeof(layout), &layout, 0, NULL, NULL, &format) != noErr) {
            fail(error, capacity, @"Cannot describe the sound"); return NULL;
        }
        w.format = format;
        if (![w.writer startWriting]) { fail(error, capacity, w.writer.error.localizedDescription); return NULL; }
        [w.writer startSessionAtSourceTime:kCMTimeZero];
        return (__bridge_retained void *)w;
    }
}
void *edit_sound_writer_open(const char *path, uint32_t bitrate, char *error, size_t capacity) {
    @try { return edit_sound_writer_open_unguarded(path, bitrate, error, capacity); } @catch (NSException *exception) { caught(exception, "edit_sound_writer_open", error, capacity); return NULL; }
}

static int edit_sound_writer_write_unguarded(void *handle, const float *samples, size_t frames, char *error, size_t capacity) {
    @autoreleasepool {
        EditSoundWriter *w = (__bridge EditSoundWriter *)handle;
        // A second at a time: bounded buffers and the writer's readiness obeyed.
        for (size_t done = 0; done < frames;) {
            if (export_cancelled(error, capacity)) return 0;
            size_t n = MIN((size_t)48000, frames - done);
            NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:30];
            // Wait for readiness, writer failure, the deadline, or Stop.
            while (!w.input.readyForMoreMediaData) {
                if (export_cancelled(error, capacity)) return 0;
                if (w.writer.status != AVAssetWriterStatusWriting || deadline.timeIntervalSinceNow < 0) {
                    fail(error, capacity, w.writer.error.localizedDescription ?: @"Native sound encoder stalled"); return 0;
                }
                [NSThread sleepForTimeInterval:0.001];
            }
            CMBlockBufferRef block = NULL;
            size_t bytes = n * 2 * sizeof(float);
            if (CMBlockBufferCreateWithMemoryBlock(NULL, NULL, bytes, NULL, NULL, 0, bytes, kCMBlockBufferAssureMemoryNowFlag, &block) != kCMBlockBufferNoErr
                || CMBlockBufferReplaceDataBytes(samples + done * 2, block, 0, bytes) != kCMBlockBufferNoErr) {
                if (block) CFRelease(block);
                fail(error, capacity, @"Cannot buffer the sound"); return 0;
            }
            CMSampleBufferRef sample = NULL;
            OSStatus made = CMAudioSampleBufferCreateReadyWithPacketDescriptions(NULL, block, w.format, (CMItemCount)n,
                CMTimeMake(w.written, 48000), NULL, &sample);
            CFRelease(block);
            if (made != noErr || !sample) { fail(error, capacity, @"Cannot wrap the sound"); return 0; }
            BOOL ok = [w.input appendSampleBuffer:sample];
            CFRelease(sample);
            if (!ok) { fail(error, capacity, w.writer.error.localizedDescription ?: @"Native sound encoder rejected samples"); return 0; }
            w.written += n;
            done += n;
        }
        return 1;
    }
}
int edit_sound_writer_write(void *handle, const float *samples, size_t frames, char *error, size_t capacity) {
    @try { return edit_sound_writer_write_unguarded(handle, samples, frames, error, capacity); } @catch (NSException *exception) { caught(exception, "edit_sound_writer_write", error, capacity); return 0; }
}

static int edit_sound_writer_finish_unguarded(void *handle, char *error, size_t capacity) {
    @autoreleasepool {
        EditSoundWriter *w = (__bridge EditSoundWriter *)handle;
        if (w.writer.status != AVAssetWriterStatusWriting) {
            fail(error, capacity, w.writer.error.localizedDescription ?: [NSString stringWithFormat:@"Native sound encoder isn't writing (status %ld)", (long)w.writer.status]);
            return 0;
        }
        if (export_cancelled(error, capacity)) return 0;
        [w.input markAsFinished];
        return finish_export_writer(w.writer, @"Native sound encoder", error, capacity);
    }
}
int edit_sound_writer_finish(void *handle, char *error, size_t capacity) {
    @try { return edit_sound_writer_finish_unguarded(handle, error, capacity); } @catch (NSException *exception) { caught(exception, "edit_sound_writer_finish", error, capacity); return 0; }
}

static void edit_sound_writer_close_unguarded(void *handle) {
    @autoreleasepool { EditSoundWriter *w = (__bridge_transfer EditSoundWriter *)handle; (void)w; }
}
void edit_sound_writer_close(void *handle) {
    @try { edit_sound_writer_close_unguarded(handle); } @catch (NSException *exception) { caught(exception, "edit_sound_writer_close", NULL, 0); }
}

// ---------------------------------------------------------------------------

@interface EditWriter : NSObject
@property AVAssetWriter *writer;
@property AVAssetWriterInput *input;
@property AVAssetWriterInputPixelBufferAdaptor *adaptor;
// The adaptor's pixel-buffer pool, held by us from the writer's start to its
// end. Read from the adaptor at each frame it was the adaptor's alone, and a
// writer failing on its own threads (the encoder refusing a setting) let go of
// it while a frame was being made from it: CoreVideo trapped on the freed pool
// (EXC_BREAKPOINT in __CF_IS_OBJC under CVPixelBufferPoolCreatePixelBuffer…,
// CI's Mac, Nov 11, caught under lldb: Check's intermittent SIGTRAP).
@property(nonatomic) CVPixelBufferPoolRef pool;
@property uint32_t width;
@property uint32_t height;
@property double fps;
// Frames come as the GPU's BT.709 TV-range 4:2:0 (I420, the same conversion as
// FFmpeg's), into 420v buffers: VideoToolbox converts nothing, and a frame is
// 1.5 bytes a pixel to read back and copy, not 4 swizzled from RGBA.
@property BOOL planar;
@end
@implementation EditWriter
- (void)dealloc {
    if (_writer.status == AVAssetWriterStatusWriting) [_writer cancelWriting];
    if (_pool) CVPixelBufferPoolRelease(_pool);
}
@end

// `flags`: 1 = a finished export (B-frames, High profile), 2 = move the index
// to the front (only when nothing rewrites the file afterwards).
static void *edit_writer_open_unguarded(const char *path, uint32_t width, uint32_t height, double fps,
                       int hevc, uint64_t bitrate, int key_interval, int flags,
                       char *error, size_t capacity) {
    @autoreleasepool {
        EditWriter *w = [EditWriter new];
        NSError *problem = nil;
        NSURL *url = [NSURL fileURLWithPath:@(path)];
        // AVAssetWriter refuses to replace a file: a stale partial one from an
        // interrupted run would otherwise send every later attempt to FFmpeg.
        [[NSFileManager defaultManager] removeItemAtURL:url error:nil];
        w.writer = [[AVAssetWriter alloc] initWithURL:url fileType:AVFileTypeMPEG4 error:&problem];
        w.writer.movieTimeScale = 600000;
        w.width = width; w.height = height; w.fps = fps;
        w.planar = (flags & 4) != 0;
        NSMutableDictionary *compression = [@{
            AVVideoAverageBitRateKey: @(bitrate), AVVideoExpectedSourceFrameRateKey: @(fps),
            AVVideoMaxKeyFrameIntervalKey: @(key_interval),
            // Previews decode each frame as it arrives; finished files can reorder.
            AVVideoAllowFrameReorderingKey: @((flags & 1) != 0)} mutableCopy];
        if ((flags & 1) && !hevc) compression[AVVideoProfileLevelKey] = AVVideoProfileLevelH264HighAutoLevel;
        w.input = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeVideo outputSettings:@{
            AVVideoCodecKey: hevc ? AVVideoCodecTypeHEVC : AVVideoCodecTypeH264,
            AVVideoWidthKey: @(width), AVVideoHeightKey: @(height),
            AVVideoColorPropertiesKey: @{
                AVVideoColorPrimariesKey: AVVideoColorPrimaries_ITU_R_709_2,
                AVVideoTransferFunctionKey: AVVideoTransferFunction_ITU_R_709_2,
                AVVideoYCbCrMatrixKey: AVVideoYCbCrMatrix_ITU_R_709_2},
            AVVideoCompressionPropertiesKey: compression
        }];
        w.input.expectsMediaDataInRealTime = NO;
        w.input.mediaTimeScale = 600000;
        w.adaptor = [AVAssetWriterInputPixelBufferAdaptor assetWriterInputPixelBufferAdaptorWithAssetWriterInput:w.input
            sourcePixelBufferAttributes:@{
                (id)kCVPixelBufferPixelFormatTypeKey: @(w.planar ? kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange : kCVPixelFormatType_32BGRA),
                (id)kCVPixelBufferWidthKey: @(width), (id)kCVPixelBufferHeightKey: @(height),
                (id)kCVPixelBufferIOSurfacePropertiesKey: @{}
            }];
        if (!w.writer || ![w.writer canAddInput:w.input]) {
            fail(error, capacity, problem.localizedDescription ?: @"Native encoder unavailable"); return NULL;
        }
        [w.writer addInput:w.input];
        w.writer.shouldOptimizeForNetworkUse = (flags & 2) != 0;
        if (![w.writer startWriting]) { fail(error, capacity, w.writer.error.localizedDescription); return NULL; }
        [w.writer startSessionAtSourceTime:kCMTimeZero];
        // The pool exists once writing has started; ours to hold until the writer goes.
        CVPixelBufferPoolRef pool = w.adaptor.pixelBufferPool;
        if (!pool) { [w.writer cancelWriting]; fail(error, capacity, w.writer.error.localizedDescription ?: @"Native encoder has no pixel buffers"); return NULL; }
        w.pool = CVPixelBufferPoolRetain(pool);
        return (__bridge_retained void *)w;
    }
}
void *edit_writer_open(const char *path, uint32_t width, uint32_t height, double fps,
                       int hevc, uint64_t bitrate, int key_interval, int flags,
                       char *error, size_t capacity) {
    @try { return edit_writer_open_unguarded(path, width, height, fps, hevc, bitrate, key_interval, flags, error, capacity); } @catch (NSException *exception) { caught(exception, "edit_writer_open", error, capacity); return NULL; }
}

// Appends one picture: `pixels` rows are `stride` bytes apart, RGBA (`rgba`)
// or BGRA. The copy into the encoder's buffer also drops any row padding.
static int edit_writer_frame_unguarded(void *handle, int64_t frame, const uint8_t *pixels, size_t length,
                      size_t stride, int rgba, char *error, size_t capacity) {
    @autoreleasepool {
        EditWriter *w = (__bridge EditWriter *)handle;
        if (w.planar ? length < (size_t)w.width * w.height * 3 / 2
                     : (stride < (size_t)w.width * 4 || length < stride * (w.height - 1) + (size_t)w.width * 4)) {
            fail(error, capacity, [NSString stringWithFormat:@"Frame of %zu bytes (rows %zu apart) is too small for the %ux%u encoder",
                                   length, stride, w.width, w.height]);
            return 0;
        }
        // Bound both the encoder's queue and the pixel-buffer pool. Offline writers
        // must obey readiness, otherwise a long export buffers the entire movie.
        // 90 s, not 30: a Mac out of memory (JJ's, Nov 2: 0.1 GB free, two
        // exports at once) held a whole export's encoder past 30 s.
        NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:90];
        CVPixelBufferRef pixel = NULL;
        // Wait for readiness and a free buffer, bounded by failure, the deadline or Stop.
        while (!pixel) {
            if (export_cancelled(error, capacity)) return 0;
            if (w.writer.status != AVAssetWriterStatusWriting || deadline.timeIntervalSinceNow < 0) {
                fail(error, capacity, w.writer.error.localizedDescription ?: @"Native encoder stalled"); return 0;
            }
            if (w.input.readyForMoreMediaData) {
                CVReturn result = CVPixelBufferPoolCreatePixelBufferWithAuxAttributes(kCFAllocatorDefault,
                    w.pool, (__bridge CFDictionaryRef)@{(id)kCVPixelBufferPoolAllocationThresholdKey: @6}, &pixel);
                if (result != kCVReturnSuccess && result != kCVReturnWouldExceedAllocationThreshold) {
                    fail(error, capacity, @"Cannot allocate native encoder pixel buffer"); return 0;
                }
            }
            if (!pixel) [NSThread sleepForTimeInterval:0.001];
        }
        CVReturn locked = CVPixelBufferLockBaseAddress(pixel, 0);
        if (locked != kCVReturnSuccess) { CFRelease(pixel); fail(error, capacity, @"Cannot lock encoder pixel buffer"); return 0; }
        if (w.planar) {
            // Y's rows as they are; U and V interleaved into the CbCr plane.
            size_t width = w.width, height = w.height;
            uint8_t *y = CVPixelBufferGetBaseAddressOfPlane(pixel, 0);
            size_t y_row = CVPixelBufferGetBytesPerRowOfPlane(pixel, 0);
            for (size_t row = 0; row < height; row++) memcpy(y + row * y_row, pixels + row * width, width);
            uint8_t *uv = CVPixelBufferGetBaseAddressOfPlane(pixel, 1);
            size_t uv_row = CVPixelBufferGetBytesPerRowOfPlane(pixel, 1);
            const uint8_t *u = pixels + width * height, *v = u + (width / 2) * (height / 2);
            for (size_t row = 0; row < height / 2; row++) {
                uint8_t *pairs = uv + row * uv_row;
                const uint8_t *u_row = u + row * (width / 2), *v_row = v + row * (width / 2);
                for (size_t i = 0; i < width / 2; i++) {
                    pairs[2 * i] = u_row[i];
                    pairs[2 * i + 1] = v_row[i];
                }
            }
            CVPixelBufferUnlockBaseAddress(pixel, 0);
            CVBufferSetAttachment(pixel, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVAttachmentMode_ShouldPropagate);
            CVBufferSetAttachment(pixel, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2, kCVAttachmentMode_ShouldPropagate);
            CVBufferSetAttachment(pixel, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2, kCVAttachmentMode_ShouldPropagate);
            BOOL ok = [w.adaptor appendPixelBuffer:pixel withPresentationTime:frame_time(frame, w.fps)];
            CFRelease(pixel);
            if (!ok) fail(error, capacity, w.writer.error.localizedDescription ?: @"Native encoder rejected frame");
            return ok;
        }
        vImage_Buffer source = {(void *)pixels, w.height, w.width, stride};
        vImage_Buffer dest = {CVPixelBufferGetBaseAddress(pixel), w.height, w.width, CVPixelBufferGetBytesPerRow(pixel)};
        vImage_Error converted = kvImageNoError;
        if (rgba) {
            const uint8_t channels[4] = {2, 1, 0, 3};
            converted = vImagePermuteChannels_ARGB8888(&source, &dest, channels, kvImageNoFlags);
        } else {
            for (size_t y = 0; y < w.height; y++) {
                memcpy((uint8_t *)dest.data + y * dest.rowBytes, pixels + y * stride, (size_t)w.width * 4);
            }
        }
        CVPixelBufferUnlockBaseAddress(pixel, 0);
        BOOL ok = converted == kvImageNoError && [w.adaptor appendPixelBuffer:pixel withPresentationTime:frame_time(frame, w.fps)];
        CFRelease(pixel);
        if (!ok) fail(error, capacity, w.writer.error.localizedDescription ?: @"Native encoder rejected frame");
        return ok;
    }
}
int edit_writer_frame(void *handle, int64_t frame, const uint8_t *pixels, size_t length,
                      size_t stride, int rgba, char *error, size_t capacity) {
    @try { return edit_writer_frame_unguarded(handle, frame, pixels, length, stride, rgba, error, capacity); } @catch (NSException *exception) { caught(exception, "edit_writer_frame", error, capacity); return 0; }
}

static int edit_writer_finish_unguarded(void *handle, int64_t frames, char *error, size_t capacity) {
    @autoreleasepool {
        EditWriter *w = (__bridge EditWriter *)handle;
        // Only a writer still writing can end its session: asked when it has failed (the encoder gave up) or
        // finished, AVAssetWriter throws ("Cannot call method when status is 3").
        if (w.writer.status != AVAssetWriterStatusWriting) {
            fail(error, capacity, w.writer.error.localizedDescription ?: [NSString stringWithFormat:@"Native encoder isn't writing (status %ld)", (long)w.writer.status]);
            return 0;
        }
        if (export_cancelled(error, capacity)) return 0;
        [w.writer endSessionAtSourceTime:frame_time(frames, w.fps)];
        [w.input markAsFinished];
        return finish_export_writer(w.writer, @"Native encoder", error, capacity);
    }
}
int edit_writer_finish(void *handle, int64_t frames, char *error, size_t capacity) {
    @try { return edit_writer_finish_unguarded(handle, frames, error, capacity); } @catch (NSException *exception) { caught(exception, "edit_writer_finish", error, capacity); return 0; }
}

static void edit_writer_close_unguarded(void *handle) {
    @autoreleasepool { EditWriter *w = (__bridge_transfer EditWriter *)handle; (void)w; }
}
void edit_writer_close(void *handle) {
    @try { edit_writer_close_unguarded(handle); } @catch (NSException *exception) { caught(exception, "edit_writer_close", NULL, 0); }
}

// ---------------------------------------------------------------------------
// Smooth slow motion: VideoToolbox's frame rate conversion (macOS 15.4+).
//
// `length` seconds of `path` from `start`, played at `speed` (below 1), as
// frames at `fps`: each output frame's moment in the source falls between two
// real frames, and the frame processor makes the picture there (motion
// interpolation, on the GPU and the Neural Engine). A pair either side of a
// cut isn't blended: the nearer real frame is used. Fitted within
// `max_w`×`max_h`, H.264 at `bitrate`, no sound. `pause` is called between
// frames and waits while foreground work runs. 1 on success.

static double edit_luma_difference(CVPixelBufferRef a, CVPixelBufferRef b) {
    // Mean absolute difference of a 32×18 grid of luma samples (0–255).
    if (CVPixelBufferGetPlaneCount(a) < 1 || CVPixelBufferGetPlaneCount(b) < 1) return 0;
    CVPixelBufferLockBaseAddress(a, kCVPixelBufferLock_ReadOnly);
    CVPixelBufferLockBaseAddress(b, kCVPixelBufferLock_ReadOnly);
    const uint8_t *ya = CVPixelBufferGetBaseAddressOfPlane(a, 0), *yb = CVPixelBufferGetBaseAddressOfPlane(b, 0);
    size_t sa = CVPixelBufferGetBytesPerRowOfPlane(a, 0), sb = CVPixelBufferGetBytesPerRowOfPlane(b, 0);
    size_t w = MIN(CVPixelBufferGetWidthOfPlane(a, 0), CVPixelBufferGetWidthOfPlane(b, 0));
    size_t h = MIN(CVPixelBufferGetHeightOfPlane(a, 0), CVPixelBufferGetHeightOfPlane(b, 0));
    double sum = 0; int count = 0;
    if (ya && yb && w > 32 && h > 18) {
        for (int gy = 0; gy < 18; gy++) for (int gx = 0; gx < 32; gx++) {
            size_t x = (gx * 2 + 1) * w / 64, y = (gy * 2 + 1) * h / 36;
            sum += abs((int)ya[y * sa + x] - (int)yb[y * sb + x]); count++;
        }
    }
    CVPixelBufferUnlockBaseAddress(b, kCVPixelBufferLock_ReadOnly);
    CVPixelBufferUnlockBaseAddress(a, kCVPixelBufferLock_ReadOnly);
    return count ? sum / count : 0;
}

// macOS 15.4–15.x has the class but not its `isSupported` (macOS 15.6, Chris, Dec 19): asking threw "unrecognized
// selector", and as this is asked inline from a cut-in plan, the exception unwound into the agent tool's Rust task and
// aborted the whole app, three times a minute while the turn resumed. Asked only when the class answers it, guarded.
static BOOL frame_rate_conversion_supported(void) {
    if (@available(macOS 15.4, *)) {
        @try {
            Class conversion = NSClassFromString(@"VTFrameRateConversionConfiguration");
            if (!conversion || ![conversion respondsToSelector:@selector(isSupported)]) return NO;
            return VTFrameRateConversionConfiguration.isSupported;
        } @catch (NSException *exception) {
            caught(exception, "edit_smooth_supported", NULL, 0);
            return NO;
        }
    }
    return NO;
}

int edit_smooth_supported(void) {
    return frame_rate_conversion_supported() ? 1 : 0;
}

static int smooth_inner(const char *path, double start, double length, double speed, double fps,
                        uint32_t max_w, uint32_t max_h, uint64_t bitrate, const char *output,
                        void (*pause)(void), char *error, size_t capacity) {
    if (@available(macOS 15.4, *)) {
    @autoreleasepool {
        if (!(speed > 0 && speed < 1) || !(fps > 0) || !(length > 0)) { fail(error, capacity, @"Smoothing needs a speed below 1, a rate and a length"); return 0; }
        if (!frame_rate_conversion_supported()) { fail(error, capacity, @"This Mac's VideoToolbox has no frame rate conversion"); return 0; }
        AVURLAsset *asset = [AVURLAsset URLAssetWithURL:[NSURL fileURLWithPath:@(path)] options:@{AVURLAssetPreferPreciseDurationAndTimingKey: @YES}];
        AVAssetTrack *track = [asset tracksWithMediaType:AVMediaTypeVideo].firstObject;
        if (!track) { fail(error, capacity, @"No video track"); return 0; }
        if (!CGAffineTransformIsIdentity(track.preferredTransform)) { fail(error, capacity, @"A rotated video is smoothed by FFmpeg"); return 0; }
        CGSize natural = track.naturalSize;
        double fit = MIN(1.0, MIN(max_w / MAX(natural.width, 2.0), max_h / MAX(natural.height, 2.0)));
        uint32_t width = MAX(2, ((uint32_t)lround(natural.width * fit)) / 2 * 2);
        uint32_t height = MAX(2, ((uint32_t)lround(natural.height * fit)) / 2 * 2);
        VTFrameRateConversionConfiguration *config = [[VTFrameRateConversionConfiguration alloc]
            initWithFrameWidth:width frameHeight:height usePrecomputedFlow:NO
            qualityPrioritization:(getenv("EDIT_SMOOTH_QUALITY") ? VTFrameRateConversionConfigurationQualityPrioritizationQuality : VTFrameRateConversionConfigurationQualityPrioritizationNormal)
            revision:VTFrameRateConversionConfiguration.defaultRevision];
        if (!config) { fail(error, capacity, @"Frame rate conversion won't take this size"); return 0; }
        NSNumber *format = config.frameSupportedPixelFormats.firstObject;
        if (!format) { fail(error, capacity, @"Frame rate conversion has no pixel format"); return 0; }
        VTFrameProcessor *processor = [[VTFrameProcessor alloc] init];
        NSError *problem = nil;
        if (![processor startSessionWithConfiguration:config error:&problem]) {
            fail(error, capacity, problem.localizedDescription ?: @"Frame rate conversion wouldn't start"); return 0;
        }
        // Source frames as decoded, then fitted into the processor's own buffers.
        NSError *readProblem = nil;
        AVAssetReader *reader = [AVAssetReader assetReaderWithAsset:asset error:&readProblem];
        AVAssetReaderTrackOutput *out = [AVAssetReaderTrackOutput assetReaderTrackOutputWithTrack:track outputSettings:@{
            (id)kCVPixelBufferPixelFormatTypeKey: format, (id)kCVPixelBufferIOSurfacePropertiesKey: @{}}];
        out.alwaysCopiesSampleData = NO;
        if (!reader || ![reader canAddOutput:out]) { [processor endSession]; fail(error, capacity, readProblem.localizedDescription ?: @"No reader"); return 0; }
        [reader addOutput:out];
        double margin = 2.0 / MAX(track.nominalFrameRate, 1.0f);
        reader.timeRange = CMTimeRangeMake(CMTimeMakeWithSeconds(MAX(start - margin, 0), 600000), CMTimeMakeWithSeconds(length + 2 * margin, 600000));
        if (![reader startReading]) { [processor endSession]; fail(error, capacity, reader.error.localizedDescription ?: @"Reader wouldn't start"); return 0; }
        VTPixelTransferSessionRef transfer = NULL;
        VTPixelTransferSessionCreate(kCFAllocatorDefault, &transfer);
        NSMutableDictionary *sourceAttributes = [config.sourcePixelBufferAttributes mutableCopy];
        sourceAttributes[(id)kCVPixelBufferWidthKey] = @(width); sourceAttributes[(id)kCVPixelBufferHeightKey] = @(height);
        NSMutableDictionary *destinationAttributes = [config.destinationPixelBufferAttributes mutableCopy];
        destinationAttributes[(id)kCVPixelBufferWidthKey] = @(width); destinationAttributes[(id)kCVPixelBufferHeightKey] = @(height);
        CVPixelBufferPoolRef sourcePool = NULL, destinationPool = NULL;
        CVPixelBufferPoolCreate(kCFAllocatorDefault, NULL, (__bridge CFDictionaryRef)sourceAttributes, &sourcePool);
        CVPixelBufferPoolCreate(kCFAllocatorDefault, NULL, (__bridge CFDictionaryRef)destinationAttributes, &destinationPool);
        // The encoder takes the processor's buffers as they are.
        NSURL *url = [NSURL fileURLWithPath:@(output)];
        [[NSFileManager defaultManager] removeItemAtURL:url error:nil];
        NSError *writeProblem = nil;
        AVAssetWriter *writer = [[AVAssetWriter alloc] initWithURL:url fileType:AVFileTypeMPEG4 error:&writeProblem];
        AVAssetWriterInput *input = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeVideo outputSettings:@{
            AVVideoCodecKey: AVVideoCodecTypeH264, AVVideoWidthKey: @(width), AVVideoHeightKey: @(height),
            AVVideoColorPropertiesKey: @{
                AVVideoColorPrimariesKey: AVVideoColorPrimaries_ITU_R_709_2,
                AVVideoTransferFunctionKey: AVVideoTransferFunction_ITU_R_709_2,
                AVVideoYCbCrMatrixKey: AVVideoYCbCrMatrix_ITU_R_709_2},
            AVVideoCompressionPropertiesKey: @{AVVideoAverageBitRateKey: @(bitrate), AVVideoExpectedSourceFrameRateKey: @(fps),
                AVVideoMaxKeyFrameIntervalKey: @((int)MAX(1, lround(fps / 2))), AVVideoAllowFrameReorderingKey: @NO,
                AVVideoProfileLevelKey: AVVideoProfileLevelH264HighAutoLevel}}];
        input.expectsMediaDataInRealTime = NO;
        AVAssetWriterInputPixelBufferAdaptor *adaptor = [AVAssetWriterInputPixelBufferAdaptor assetWriterInputPixelBufferAdaptorWithAssetWriterInput:input sourcePixelBufferAttributes:nil];
        BOOL ok = writer && [writer canAddInput:input];
        if (ok) { [writer addInput:input]; writer.shouldOptimizeForNetworkUse = YES; ok = [writer startWriting]; }
        if (ok) [writer startSessionAtSourceTime:kCMTimeZero];
        NSString *why = ok ? nil : (writeProblem.localizedDescription ?: writer.error.localizedDescription ?: @"Encoder unavailable");
        // Two real frames either side of the moment, with their source PTS.
        CVPixelBufferRef before = NULL, after = NULL;
        CMTime beforePTS = kCMTimeInvalid, afterPTS = kCMTimeInvalid;
        BOOL ended = NO, cut = NO;
        CVPixelBufferRef (^next)(CMTime *) = ^CVPixelBufferRef(CMTime *at) {
            for (;;) {
                CMSampleBufferRef sample = [out copyNextSampleBuffer];
                if (!sample) return NULL;
                CVImageBufferRef image = CMSampleBufferGetImageBuffer(sample);
                CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
                if (!image || !CMTIME_IS_NUMERIC(pts)) { CFRelease(sample); continue; }
                *at = pts;
                CVPixelBufferRef fitted = NULL;
                CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, sourcePool, &fitted);
                if (fitted && VTPixelTransferSessionTransferImage(transfer, image, fitted) != noErr) { CVPixelBufferRelease(fitted); fitted = NULL; }
                CFRelease(sample);
                return fitted;
            }
        };
        if (ok) {
            before = next(&beforePTS);
            if (before) after = next(&afterPTS);
            if (!after) ended = YES;
            if (before && after) cut = edit_luma_difference(before, after) > 28;
        }
        if (ok && !before) { ok = NO; why = reader.error.localizedDescription ?: @"No frames in that stretch"; }
        double t1 = CMTimeGetSeconds(afterPTS);
        int64_t frames = (int64_t)ceil(length / speed * fps);
        for (int64_t k = 0; ok && k < frames; ) {
            if (pause) pause();
            double t = start + (double)k / fps * speed;
            // Move the pair up to the moment.
            while (!ended && t >= t1) {
                CVPixelBufferRelease(before); before = after; beforePTS = afterPTS;
                after = next(&afterPTS);
                if (!after) { ended = YES; break; }
                t1 = CMTimeGetSeconds(afterPTS);
                cut = edit_luma_difference(before, after) > 28;
            }
            double t0 = CMTimeGetSeconds(beforePTS);
            // Every output moment inside this pair, in one request.
            NSMutableArray<NSNumber *> *phases = [NSMutableArray array];
            NSMutableArray<NSNumber *> *slots = [NSMutableArray array];
            int64_t first = k;
            while (k < frames) {
                double at = start + (double)k / fps * speed;
                if (!ended && at >= t1) break;
                double phase = ended ? 0 : (at - t0) / MAX(t1 - t0, 1e-6);
                [slots addObject:@(phase)];
                if (!ended && !cut && phase > 0.02 && phase < 0.98) [phases addObject:@(phase)];
                k++;
                if (ended) break;
            }
            NSMutableArray<VTFrameProcessorFrame *> *made = [NSMutableArray array];
            // Our own hold on each interpolated buffer until it's encoded.
            NSMutableArray *kept = [NSMutableArray array];
            if (phases.count > 0) {
                NSMutableArray<VTFrameProcessorFrame *> *destinations = [NSMutableArray array];
                for (NSUInteger i = 0; i < phases.count; i++) {
                    CVPixelBufferRef buffer = NULL;
                    CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, destinationPool, &buffer);
                    if (!buffer) { ok = NO; why = @"Cannot allocate interpolated frames"; break; }
                    double at = t0 + phases[i].doubleValue * (t1 - t0);
                    [kept addObject:(__bridge id)buffer];
                    [destinations addObject:[[VTFrameProcessorFrame alloc] initWithBuffer:buffer presentationTimeStamp:CMTimeMakeWithSeconds(at, 600000)]];
                    CVPixelBufferRelease(buffer);
                }
                if (!ok) break;
                VTFrameProcessorFrame *source = [[VTFrameProcessorFrame alloc] initWithBuffer:before presentationTimeStamp:CMTimeMakeWithSeconds(t0, 600000)];
                VTFrameProcessorFrame *target = [[VTFrameProcessorFrame alloc] initWithBuffer:after presentationTimeStamp:CMTimeMakeWithSeconds(t1, 600000)];
                VTFrameRateConversionParameters *parameters = [[VTFrameRateConversionParameters alloc] initWithSourceFrame:source nextFrame:target
                    opticalFlow:nil interpolationPhase:phases submissionMode:VTFrameRateConversionParametersSubmissionModeSequential destinationFrames:destinations];
                // The processor reads untagged frames as they are; a frame tagged
                // Rec. 709 (phone footage) it turns to linear light, and its own
                // frames come out linear and untagged, so the encoder made them
                // far darker than the real ones: a flicker on every made frame
                // (drafts of Nov 5: 137 in a real frame, 26 in a made
                // one). Untagged while it works; then the real frames get their
                // tags back and the made frames the same ones.
                CFDictionaryRef beforeTags = CVBufferCopyAttachments(before, kCVAttachmentMode_ShouldPropagate);
                CFDictionaryRef beforeOwn = CVBufferCopyAttachments(before, kCVAttachmentMode_ShouldNotPropagate);
                CFDictionaryRef afterTags = CVBufferCopyAttachments(after, kCVAttachmentMode_ShouldPropagate);
                CFDictionaryRef afterOwn = CVBufferCopyAttachments(after, kCVAttachmentMode_ShouldNotPropagate);
                CVBufferRemoveAllAttachments(before); CVBufferRemoveAllAttachments(after);
                NSError *processProblem = nil;
                BOOL processed = parameters && [processor processWithParameters:parameters error:&processProblem];
                void (^restore)(CVBufferRef, CFDictionaryRef, CFDictionaryRef) = ^(CVBufferRef buffer, CFDictionaryRef shared, CFDictionaryRef own) {
                    if (shared) CVBufferSetAttachments(buffer, shared, kCVAttachmentMode_ShouldPropagate);
                    if (own) CVBufferSetAttachments(buffer, own, kCVAttachmentMode_ShouldNotPropagate);
                };
                restore(before, beforeTags, beforeOwn);
                restore(after, afterTags, afterOwn);
                for (VTFrameProcessorFrame *frame in destinations) restore(frame.buffer, beforeTags, beforeOwn);
                if (beforeTags) CFRelease(beforeTags);
                if (beforeOwn) CFRelease(beforeOwn);
                if (afterTags) CFRelease(afterTags);
                if (afterOwn) CFRelease(afterOwn);
                if (!processed) {
                    ok = NO; why = processProblem.localizedDescription ?: @"Frame rate conversion failed"; break;
                }
                [made addObjectsFromArray:destinations];
            }
            NSUInteger used = 0;
            for (NSUInteger i = 0; ok && i < slots.count; i++) {
                double phase = slots[i].doubleValue;
                CVPixelBufferRef picture;
                int64_t frame = first + (int64_t)i;
                if (ended) picture = before;
                else if (!cut && phase > 0.02 && phase < 0.98) picture = made[used++].buffer;
                else {
                    double at = start + (double)frame / fps * speed;
                    picture = at_or_after_midpoint(at, beforePTS, afterPTS) ? after : before;
                }
                NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:30];
                while (!input.readyForMoreMediaData && writer.status == AVAssetWriterStatusWriting && deadline.timeIntervalSinceNow > 0) usleep(1000);
                if (writer.status != AVAssetWriterStatusWriting || ![adaptor appendPixelBuffer:picture withPresentationTime:frame_time(frame, fps)]) {
                    ok = NO; why = writer.error.localizedDescription ?: @"Encoder stalled";
                }
            }
        }
        CVPixelBufferRelease(before); CVPixelBufferRelease(after);
        [reader cancelReading];
        [processor endSession];
        if (transfer) { VTPixelTransferSessionInvalidate(transfer); CFRelease(transfer); }
        if (sourcePool) CVPixelBufferPoolRelease(sourcePool);
        if (destinationPool) CVPixelBufferPoolRelease(destinationPool);
        if (ok) {
            [input markAsFinished];
            dispatch_semaphore_t done = dispatch_semaphore_create(0);
            [writer finishWritingWithCompletionHandler:^{ dispatch_semaphore_signal(done); }];
            if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 120 * NSEC_PER_SEC)) || writer.status != AVAssetWriterStatusCompleted) {
                ok = NO; why = writer.error.localizedDescription ?: @"Encoder wouldn't finish";
            }
        }
        if (!ok) {
            if (writer.status == AVAssetWriterStatusWriting) [writer cancelWriting];
            [[NSFileManager defaultManager] removeItemAtURL:url error:nil];
            fail(error, capacity, why ?: @"Smoothing failed");
            return 0;
        }
        return 1;
    }
    }
    fail(error, capacity, @"Smoothing on VideoToolbox needs macOS 15.4");
    return 0;
}

// VideoToolbox's frame processor can throw an Objective-C exception (Oct 23,
// a smoothed B-roll shot while two reviews were being shared): it isn't a
// Rust panic, so `util::catch` couldn't stop it and the whole server aborted.
// Here it becomes an error, and the shot is smoothed by FFmpeg instead.
int edit_smooth(const char *path, double start, double length, double speed, double fps,
                uint32_t max_w, uint32_t max_h, uint64_t bitrate, const char *output,
                void (*pause)(void), char *error, size_t capacity) {
    @try {
        return smooth_inner(path, start, length, speed, fps, max_w, max_h, bitrate, output, pause, error, capacity);
    } @catch (NSException *exception) {
        fail(error, capacity, [NSString stringWithFormat:@"VideoToolbox stopped smoothing: %@ (%@)", exception.reason ?: @"no reason given", exception.name]);
        return 0;
    }
}


// The Keychain, for the sign-in's refresh token (edit-server's keychain.rs,
// which picks the account). The login keychain's classic items, through the
// SecItem calls, never prompting: an item this program isn't trusted for
// answers errSecAuthFailed (-25293) or errSecInteractionNotAllowed (-25308),
// and keychain.rs moves on to another account. Answers are OSStatus codes (0:
// done).
//
// A new item trusts the programs it's given (SecAccessCreate), not only the
// one that adds it, the default. Edit.app has two (the window, which serves
// in itself, and Contents/Resources/edit), and each is trusted by its
// designated requirement (its identifier and Edit's team), so every later
// nightly of either reads it, wherever the app is. The default trust is what
// broke sign-in on nightly-138/139 (Dec 16): the Bun server, running as
// Resources/edit, had made `native-home-…`, and the window that serves now
// couldn't read it (-25293), nor delete it (-25244). Never trusted is
// anything outside Edit.app: an item /usr/bin/security makes is readable by
// anything running as the user, through that tool (the audit, Oct 23). The
// data-protection keychain would need keychain-access-groups, an entitlement
// only a provisioning profile grants, which Resources/edit (a bare program)
// can't carry.
static NSDictionary *keychain_item(const char *service, const char *account) {
    return @{
        (id)kSecClass: (id)kSecClassGenericPassword,
        (id)kSecAttrService: [NSString stringWithUTF8String:service],
        (id)kSecAttrAccount: [NSString stringWithUTF8String:account],
    };
}

// `modified`: when the item last changed, in seconds since 1970.
int edit_keychain_get(const char *service, const char *account, char *out, size_t capacity, size_t *length,
                      double *modified) {
    @autoreleasepool {
        SecKeychainSetUserInteractionAllowed(false);
        NSMutableDictionary *query = [keychain_item(service, account) mutableCopy];
        query[(id)kSecReturnData] = @YES;
        query[(id)kSecReturnAttributes] = @YES;
        query[(id)kSecMatchLimit] = (id)kSecMatchLimitOne;
        CFTypeRef found = NULL;
        OSStatus status = SecItemCopyMatching((__bridge CFDictionaryRef)query, &found);
        if (status != errSecSuccess) return (int)status;
        NSDictionary *answer = (__bridge_transfer NSDictionary *)found;
        NSData *data = answer[(id)kSecValueData];
        if (![data isKindOfClass:[NSData class]]) return (int)errSecDecode;
        if (data.length + 1 > capacity) return (int)errSecBufferTooSmall;
        memcpy(out, data.bytes, data.length);
        out[data.length] = 0;
        *length = data.length;
        NSDate *changed = answer[(id)kSecAttrModificationDate];
        *modified = [changed isKindOfClass:[NSDate class]] ? changed.timeIntervalSince1970 : 0;
        return 0;
    }
}

// Who a new item trusts: this program and each of `trusted` (paths) that is a
// signed program. Only what can be trusted is: NULL leaves the default (this
// program alone).
static SecAccessRef keychain_access(const char *service, const char *const *trusted, size_t count) {
    NSMutableArray *programs = [NSMutableArray array];
    SecTrustedApplicationRef program = NULL;
    if (SecTrustedApplicationCreateFromPath(NULL, &program) == errSecSuccess) {
        [programs addObject:(__bridge_transfer id)program];
    }
    for (size_t index = 0; index < count; index++) {
        program = NULL;
        if (SecTrustedApplicationCreateFromPath(trusted[index], &program) == errSecSuccess) {
            [programs addObject:(__bridge_transfer id)program];
        }
    }
    if (programs.count < 2) return NULL;
    SecAccessRef access = NULL;
    NSString *name = [NSString stringWithUTF8String:service];
    if (SecAccessCreate((__bridge CFStringRef)name, (__bridge CFArrayRef)programs, &access) != errSecSuccess) {
        return NULL;
    }
    return access;
}

int edit_keychain_set(const char *service, const char *account, const char *value, const char *const *trusted,
                      size_t count) {
    @autoreleasepool {
        SecKeychainSetUserInteractionAllowed(false);
        NSDictionary *item = keychain_item(service, account);
        NSData *data = [NSData dataWithBytes:value length:strlen(value)];
        OSStatus status = SecItemUpdate((__bridge CFDictionaryRef)item, (__bridge CFDictionaryRef) @{(id)kSecValueData: data});
        if (status != errSecItemNotFound) return (int)status;
        NSMutableDictionary *added = [item mutableCopy];
        added[(id)kSecValueData] = data;
        SecAccessRef access = keychain_access(service, trusted, count);
        if (access) added[(id)kSecAttrAccess] = (__bridge_transfer id)access;
        return (int)SecItemAdd((__bridge CFDictionaryRef)added, NULL);
    }
}

int edit_keychain_delete(const char *service, const char *account) {
    @autoreleasepool {
        SecKeychainSetUserInteractionAllowed(false);
        OSStatus status = SecItemDelete((__bridge CFDictionaryRef)keychain_item(service, account));
        return status == errSecItemNotFound ? 0 : (int)status;
    }
}
