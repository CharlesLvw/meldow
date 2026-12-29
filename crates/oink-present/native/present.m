#import <AppKit/AppKit.h>
#import <AVFoundation/AVFoundation.h>
#import <QuartzCore/QuartzCore.h>
#import <VideoToolbox/VideoToolbox.h>

// Rust supplies physical pixels measured from the top left. The host view
// and all of its layers use points measured from the bottom left.
typedef struct {
    int32_t x, y, width, height;
} OinkRect;

typedef struct {
    OinkRect viewport, video, cursor;
    bool visible;
} OinkLayout;

CGRect oink_present_points(OinkRect rect, double parentHeight, double scale) {
    return CGRectMake(rect.x / scale, parentHeight - ((double)rect.y + rect.height) / scale,
                      rect.width / scale, rect.height / scale);
}

// Both layer frames are relative to the viewport. Letterboxing and the
// clipped toolbar never belong to the remote pointer.
CGRect oink_present_pointer_area(CGRect clip, CGRect video, CGRect cursor, bool visible) {
    CGRect picture = CGRectIntersection((CGRect){CGPointZero, clip.size}, video);
    if (!visible || CGRectIsEmpty(CGRectIntersection(cursor, picture))) return CGRectZero;
    return CGRectOffset(picture, clip.origin.x, clip.origin.y);
}

@class OinkSurface;

@interface OinkPictureView : NSView {
    id _localEvents;
    bool _remoteVisible;
}
- (void)remotePointerIn:(CGRect)area;
@property(nonatomic, weak) OinkSurface *surface;
@end

// Only the main thread accesses the NSView. The presentation thread enqueues
// images on the renderer. Geometry and cursor changes share a separate serial
// queue, so neither a slow decode nor the AppKit event loop delays the cursor.
@interface OinkSurface : NSObject {
    dispatch_queue_t _queue;
    CALayer *_viewport, *_cursor;
    AVSampleBufferDisplayLayer *_video;
    OinkLayout _layout;
    double _height, _scale;
    bool _posted, _pointerPosted;
    CGRect _pointerArea;
    NSData *_pendingImage;
    size_t _widthPixels, _heightPixels;
}
@property(nonatomic) OinkPictureView *view;
@property(nonatomic, readonly) AVSampleBufferVideoRenderer *renderer;
- (void)resize:(double)height scale:(double)scale;
- (void)update:(OinkLayout)layout pixels:(const uint8_t *)pixels width:(size_t)width height:(size_t)height;
@end

@implementation OinkPictureView
// AppKit cancels this temporary request on the first movement, even if
// the input router consumes the event. Never change the hide/unhide count.
- (void)restorePointer:(NSNotification *)note {
    if (!_localEvents) return;
    [NSEvent removeMonitor:_localEvents];
    _localEvents = nil;
    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    [center removeObserver:self name:NSWindowDidResignKeyNotification object:self.window];
    [center removeObserver:self name:NSWindowDidMoveNotification object:self.window];
    [NSCursor setHiddenUntilMouseMoves:NO];
}
- (void)viewWillMoveToWindow:(NSWindow *)window {
    [self restorePointer:nil];
    [super viewWillMoveToWindow:window];
}
- (void)remotePointerIn:(CGRect)area {
    BOOL wasVisible = _remoteVisible;
    _remoteVisible = !CGRectIsEmpty(area);
    NSWindow *window = self.window;
    NSPoint point = [self convertPoint:window.mouseLocationOutsideOfEventStream fromView:nil];
    if (!_remoteVisible || !window.isKeyWindow || !NSApp.isActive ||
        !NSPointInRect(point, NSIntersectionRect(area, self.visibleRect))) {
        [self restorePointer:nil];
        return;
    }
    // Only the transition to a visible remote cursor can take ownership.
    // Resizing and subsequent positions must never hide a moving local one.
    if (wasVisible || [NSWindow windowNumberAtPoint:NSEvent.mouseLocation belowWindowWithWindowNumber:0] != window.windowNumber)
        return;
    __weak OinkPictureView *weakView = self;
    NSEventMask mask = NSEventMaskLeftMouseDown | NSEventMaskRightMouseDown | NSEventMaskOtherMouseDown |
        NSEventMaskMouseMoved | NSEventMaskLeftMouseDragged | NSEventMaskRightMouseDragged | NSEventMaskOtherMouseDragged;
    _localEvents = [NSEvent addLocalMonitorForEventsMatchingMask:mask handler:^NSEvent *(NSEvent *event) {
        [weakView restorePointer:nil];
        return event;
    }];
    if (!_localEvents) return;
    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    [center addObserver:self selector:@selector(restorePointer:) name:NSWindowDidResignKeyNotification object:window];
    [center addObserver:self selector:@selector(restorePointer:) name:NSWindowDidMoveNotification object:window];
    [NSCursor setHiddenUntilMouseMoves:YES];
}
- (NSView *)hitTest:(NSPoint)point {
    return nil;
}
- (void)setFrameSize:(NSSize)size {
    [super setFrameSize:size];
    [self.surface resize:self.bounds.size.height scale:self.window.backingScaleFactor];
}
- (void)viewDidChangeBackingProperties {
    [super viewDidChangeBackingProperties];
    [self.surface resize:self.bounds.size.height scale:self.window.backingScaleFactor];
}
@end

static CGImageRef cursor_image(NSData *pixels, size_t width, size_t height) CF_RETURNS_RETAINED {
    CGDataProviderRef data = CGDataProviderCreateWithCFData((__bridge CFDataRef)pixels);
    CGColorSpaceRef rgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    CGImageRef image = CGImageCreate(width, height, 8, 32, width * 4, rgb,
        kCGBitmapByteOrder32Little | kCGImageAlphaPremultipliedFirst, data, NULL,
        false, kCGRenderingIntentDefault);
    CGColorSpaceRelease(rgb);
    CGDataProviderRelease(data);
    return image;
}

@implementation OinkSurface
- (instancetype)initWithContent:(NSView *)content {
    if (!(self = [super init])) return nil;
    _queue = dispatch_queue_create("app.meldow.picture.layers", DISPATCH_QUEUE_SERIAL);
    _height = content.bounds.size.height;
    _scale = content.window.backingScaleFactor;

    _view = [[OinkPictureView alloc] initWithFrame:content.bounds];
    _view.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
    // A layer-hosting view leaves management of its layer tree to us.
    _view.layer = [CALayer layer];
    _view.wantsLayer = YES;
    _viewport = [CALayer layer];
    _viewport.backgroundColor = CGColorGetConstantColor(kCGColorBlack);
    _viewport.hidden = YES;
    _viewport.masksToBounds = YES;
    _video = [AVSampleBufferDisplayLayer layer];
    _video.videoGravity = AVLayerVideoGravityResize;
    _renderer = _video.sampleBufferRenderer;
    _cursor = [CALayer layer];
    _cursor.hidden = YES;
    [_viewport addSublayer:_video];
    [_viewport addSublayer:_cursor];
    [_view.layer addSublayer:_viewport];
    [content addSubview:_view positioned:NSWindowAbove relativeTo:nil];
    _view.surface = self;
    return self;
}

// Both producers replace the pending state. Keep the last shape change
// even if a newer position arrives before the layer queue has run.
- (void)post {
    if (_posted) return;
    _posted = true;
    dispatch_async(_queue, ^{
        @autoreleasepool {
            [self applyLayout];
        }
    });
}

- (void)resize:(double)height scale:(double)scale {
    if (scale <= 0) return;
    @synchronized (self) {
        _height = height;
        _scale = scale;
        [self post];
    }
}

- (void)update:(OinkLayout)layout pixels:(const uint8_t *)pixels width:(size_t)width height:(size_t)height {
    @synchronized (self) {
        _layout = layout;
        if (pixels) {
            _pendingImage = [[NSData alloc] initWithBytes:pixels length:width * height * 4];
            _widthPixels = width;
            _heightPixels = height;
        }
        [self post];
    }
}

- (void)applyLayout {
    OinkLayout layout;
    double height, scale;
    size_t w, h;
    NSData *pixels;
    @synchronized (self) {
        layout = _layout;
        height = _height;
        scale = _scale;
        pixels = _pendingImage;
        w = _widthPixels;
        h = _heightPixels;
        _pendingImage = nil;
        _posted = false;
    }
    CGRect clip = oink_present_points(layout.viewport, height, scale);
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    _viewport.hidden = !layout.visible || CGRectIsEmpty(clip);
    _viewport.frame = clip;
    // Keep the same top edge when the toolbar reduces the clipping height.
    _video.frame = oink_present_points(layout.video, clip.size.height, scale);
    if (pixels) _cursor.contents = CFBridgingRelease(cursor_image(pixels, w, h));
    _cursor.hidden = layout.cursor.width == 0;
    _cursor.frame = oink_present_points(layout.cursor, clip.size.height, scale);
    [CATransaction commit];

    // Keep remote motion off the AppKit queue. A busy main thread only
    // needs the latest visible area, including a hide or a detached view.
    CGRect area = oink_present_pointer_area(clip, _video.frame, _cursor.frame,
                                           !_viewport.hidden && !_cursor.hidden && _cursor.contents);
    @synchronized (self) {
        if (CGRectEqualToRect(_pointerArea, area)) return;
        _pointerArea = area;
        if (_pointerPosted) return;
        _pointerPosted = true;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        CGRect latest;
        @synchronized (self) {
            latest = self->_pointerArea;
            self->_pointerPosted = false;
        }
        [self.view remotePointerIn:latest];
    });
}
@end

void *oink_present_create(intptr_t parent, OinkRect *initial) {
    @autoreleasepool {
        if (!parent || !NSThread.isMainThread) return NULL;
        // Never dereference a stale or foreign pointer supplied by the caller.
        for (NSWindow *window in NSApp.windows) {
            if ((intptr_t)(__bridge void *)window != parent) continue;
            NSView *content = window.contentView;
            if (!content) return NULL;
            NSSize size = [content convertRectToBacking:content.bounds].size;
            *initial = (OinkRect){0, 0, (int32_t)size.width, (int32_t)size.height};
            OinkSurface *surface = [[OinkSurface alloc] initWithContent:content];
            return (__bridge_retained void *)surface;
        }
        return NULL;
    }
}

void oink_present_update(void *handle, OinkLayout layout, const uint8_t *pixels, size_t width, size_t height) {
    @autoreleasepool {
        [(__bridge OinkSurface *)handle update:layout pixels:pixels width:width height:height];
    }
}

void oink_present_close(void *handle) {
    dispatch_async(dispatch_get_main_queue(), ^{
        OinkSurface *surface = (__bridge_transfer OinkSurface *)handle;
        surface.view.surface = nil;
        [surface.view removeFromSuperview];
        surface.view = nil;
    });
}

bool oink_present_supported(void) {
    return !NSThread.isMainThread && VTIsHardwareDecodeSupported(kCMVideoCodecType_H264);
}

// A synchronous session produces exactly one image for one access unit. Its
// output lives until the next decode, so a batch only retains the last image.
@interface OinkDecoder : NSObject {
@public
    CMVideoFormatDescriptionRef format;
    VTDecompressionSessionRef session;
    CVPixelBufferRef image;
    OSStatus result;
    CMSampleTimingInfo timing;
}
@end

@implementation OinkDecoder
- (void)dealloc {
    if (session) {
        VTDecompressionSessionInvalidate(session);
        CFRelease(session);
    }
    if (format) CFRelease(format);
    if (image) CVPixelBufferRelease(image);
}
@end

static void decoded(void *context, void *frame, OSStatus status, VTDecodeInfoFlags flags,
                    CVImageBufferRef image, CMTime timestamp, CMTime duration) {
    (void)context;
    (void)timestamp;
    (void)duration;
    OinkDecoder *decoder = (__bridge OinkDecoder *)frame;
    decoder->result = status;
    if (status == noErr && image && !(flags & kVTDecodeInfo_FrameDropped)) {
        decoder->image = CVPixelBufferRetain(image);
    }
}

void *oink_present_decoder(const uint8_t *sps, size_t spsLength, const uint8_t *pps, size_t ppsLength,
                           uint32_t width, uint32_t height, OSStatus *status) {
    @autoreleasepool {
        OinkDecoder *decoder = [OinkDecoder new];
        const uint8_t *sets[] = {sps, pps};
        size_t lengths[] = {spsLength, ppsLength};
        *status = CMVideoFormatDescriptionCreateFromH264ParameterSets(NULL, 2, sets, lengths, 4, &decoder->format);
        if (*status != noErr) return NULL;
        CMVideoDimensions size = CMVideoFormatDescriptionGetDimensions(decoder->format);
        if (size.width != (int32_t)width || size.height != (int32_t)height) {
            *status = kVTVideoDecoderBadDataErr;
            return NULL;
        }
        NSDictionary *spec = @{(__bridge NSString *)kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: @YES};
        NSDictionary *buffers = @{(__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{}};
        VTDecompressionOutputCallbackRecord callback = {decoded, NULL};
        *status = VTDecompressionSessionCreate(NULL, decoder->format, (__bridge CFDictionaryRef)spec,
                                               (__bridge CFDictionaryRef)buffers, &callback, &decoder->session);
        if (*status != noErr) return NULL;
        *status = VTSessionSetProperty(decoder->session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
        if (*status != noErr) return NULL;
        return (__bridge_retained void *)decoder;
    }
}

void oink_present_decoder_close(void *handle) {
    @autoreleasepool {
        OinkDecoder *decoder = (__bridge_transfer OinkDecoder *)handle;
        (void)decoder;
    }
}

OSStatus oink_present_decode(void *handle, const uint8_t *bytes, size_t length, int64_t time, int64_t duration) {
    @autoreleasepool {
        OinkDecoder *decoder = (__bridge OinkDecoder *)handle;
        if (decoder->image) {
            CVPixelBufferRelease(decoder->image);
            decoder->image = NULL;
        }
        decoder->timing = (CMSampleTimingInfo){CMTimeMake(duration, 10000000), CMTimeMake(time, 10000000), kCMTimeInvalid};
        // Neither asynchronous nor temporal processing is enabled. The callback
        // runs before DecodeFrame returns and the sample borrows Rust's bytes
        // only for this call.
        CMBlockBufferRef block = NULL;
        OSStatus status = CMBlockBufferCreateWithMemoryBlock(NULL, (void *)bytes, length, kCFAllocatorNull,
                                                            NULL, 0, length, 0, &block);
        if (status != noErr) return status;
        CMSampleBufferRef sample = NULL;
        status = CMSampleBufferCreateReady(NULL, block, decoder->format, 1, 1, &decoder->timing, 1, &length, &sample);
        CFRelease(block);
        if (status != noErr) return status;
        decoder->result = kVTVideoDecoderBadDataErr;
        status = VTDecompressionSessionDecodeFrame(decoder->session, sample, 0, handle, NULL);
        CFRelease(sample);
        if (status != noErr) return status;
        if (decoder->result != noErr) return decoder->result;
        return decoder->image ? noErr : kVTVideoDecoderBadDataErr;
    }
}

static bool healthy(AVSampleBufferVideoRenderer *renderer) {
    if (renderer.status != AVQueuedSampleBufferRenderingStatusFailed && !renderer.requiresFlushToResumeDecoding)
        return true;
    [renderer flush];
    return false;
}

// An accepted sample can still fail asynchronously. Only a later observation
// of the rendering state confirms recovery from a previous failure.
int32_t oink_present_status(void *handle) {
    @autoreleasepool {
        AVSampleBufferVideoRenderer *renderer = [(__bridge OinkSurface *)handle renderer];
        if (!healthy(renderer)) return -1;
        return renderer.status == AVQueuedSampleBufferRenderingStatusRendering ? 1 : 0;
    }
}

OSStatus oink_present_enqueue(void *handle, void *decoderHandle) {
    @autoreleasepool {
        AVSampleBufferVideoRenderer *renderer = [(__bridge OinkSurface *)handle renderer];
        if (!healthy(renderer)) return kVTVideoDecoderMalfunctionErr;
        OinkDecoder *decoder = (__bridge OinkDecoder *)decoderHandle;
        CMVideoFormatDescriptionRef format = NULL;
        OSStatus status = CMVideoFormatDescriptionCreateForImageBuffer(NULL, decoder->image, &format);
        if (status != noErr) return status;
        CMSampleBufferRef sample = NULL;
        status = CMSampleBufferCreateReadyWithImageBuffer(NULL, decoder->image, format, &decoder->timing, &sample);
        CFRelease(format);
        if (status != noErr) return status;
        CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, true);
        CFMutableDictionaryRef properties = (CFMutableDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
        CFDictionarySetValue(properties, kCMSampleAttachmentKey_DisplayImmediately, kCFBooleanTrue);
        [renderer enqueueSampleBuffer:sample];
        CFRelease(sample);
        return healthy(renderer) ? noErr : kVTVideoDecoderMalfunctionErr;
    }
}
