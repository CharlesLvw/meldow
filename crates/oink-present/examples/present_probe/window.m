// The probe has a plain view where the viewer normally has web content.
// The video overlay must leave hit testing to that view.
#import <AppKit/AppKit.h>
#import <AVFoundation/AVFoundation.h>
#import <QuartzCore/QuartzCore.h>

intptr_t oink_probe_open(int32_t *width, int32_t *height, uint32_t *hz) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [NSApp finishLaunching];
        NSWindow *window = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 640, 360)
                                                      styleMask:NSWindowStyleMaskTitled
                                                        backing:NSBackingStoreBuffered defer:NO];
        window.releasedWhenClosed = NO;
        window.movable = NO;
        window.title = @"Meldow display probe";
        window.backgroundColor = NSColor.darkGrayColor;
        NSView *content = window.contentView;
        [content addSubview:[[NSView alloc] initWithFrame:content.bounds]];
        [window center];
        [window orderFrontRegardless];
        NSRect backing = [content convertRectToBacking:content.bounds];
        *hz = (uint32_t)window.screen.maximumFramesPerSecond;
        *width = (int32_t)NSWidth(backing);
        *height = (int32_t)NSHeight(backing);
        return (intptr_t)(__bridge_retained void *)window;
    }
}

void oink_probe_close(intptr_t parent) {
    @autoreleasepool {
        NSWindow *window = (__bridge_transfer NSWindow *)(void *)parent;
        [window close];
    }
}

void oink_probe_pump(double seconds) {
    @autoreleasepool {
        NSDate *end = [NSDate dateWithTimeIntervalSinceNow:seconds];
        do {
            NSEvent *event = [NSApp nextEventMatchingMask:NSEventMaskAny untilDate:end
                                                   inMode:NSDefaultRunLoopMode dequeue:YES];
            if (!event) break;
            [NSApp sendEvent:event];
        } while (end.timeIntervalSinceNow > 0);
        [NSApp updateWindows];
    }
}

bool oink_probe_detached(intptr_t parent) {
    @autoreleasepool {
        NSWindow *window = (__bridge NSWindow *)(void *)parent;
        return window.contentView.subviews.count == 1;
    }
}

// The test uses only 16:9 placements, so the video should always fill the
// original rectangle, even when the bottom is clipped for the toolbar.
const char *oink_probe_mismatch(intptr_t parent, int32_t x, int32_t y, int32_t width, int32_t height,
                                int32_t clip, int32_t cursorQuarters) {
    @autoreleasepool {
        NSWindow *window = (__bridge NSWindow *)(void *)parent;
        NSView *content = window.contentView;
        NSView *overlay = content.subviews.lastObject;
        CALayer *container = overlay.layer.sublayers.firstObject;
        AVSampleBufferDisplayLayer *video = (AVSampleBufferDisplayLayer *)container.sublayers.firstObject;
        if (![video isKindOfClass:AVSampleBufferDisplayLayer.class] || !container.masksToBounds)
            return "missing video layer or clip container";
        bool hidden = overlay.hidden || container.hidden || overlay.layer.hidden;
        if (clip == 0) return hidden ? NULL : "picture still visible";
        if (hidden || video.hidden) return "picture still hidden";
        if (video.sampleBufferRenderer.status != AVQueuedSampleBufferRenderingStatusRendering)
            return "renderer is not rendering";
        if (@available(macOS 14.4, *)) {
            if (!video.readyForDisplay) return "video layer is not ready for display";
        }
        CGFloat scale = window.backingScaleFactor;
        CGFloat top = NSHeight(content.bounds) - y / scale;
        CGRect viewport = CGRectMake(x / scale, top - clip / scale, width / scale, clip / scale);
        CGRect picture = CGRectMake(x / scale, top - height / scale, width / scale, height / scale);
        if (!CGRectEqualToRect(container.frame, viewport)) return "wrong clip rectangle";
        if (!CGRectEqualToRect([video convertRect:video.bounds toLayer:overlay.layer], picture))
            return "wrong video rectangle";
        NSPoint middle = NSMakePoint(NSMidX(viewport), NSMidY(viewport));
        if ([content hitTest:[content convertPoint:middle toView:content.superview]] != content.subviews.firstObject)
            return "picture blocked hit testing";
        CALayer *cursor = container.sublayers.lastObject;
        bool cursorVisible = cursor != video && !cursor.hidden && cursor.contents;
        if (!cursorQuarters) return cursorVisible ? "cursor still visible" : NULL;
        if (!cursorVisible) return "cursor still hidden";
        CGRect image = [cursor convertRect:cursor.bounds toLayer:overlay.layer];
        CGFloat fraction = cursorQuarters / 4.0;
        CGFloat hotX = NSMinX(picture) + NSWidth(picture) * fraction;
        CGFloat hotY = NSMaxY(picture) - NSHeight(picture) * fraction;
        if (fabs(NSMidX(image) - hotX) > 1 / scale || fabs(NSMidY(image) - hotY) > 1 / scale)
            return "wrong cursor hot spot";
        if (NSWidth(image) != NSWidth(picture) * 24 / 640 || NSHeight(image) != NSHeight(picture) * 24 / 360)
            return "wrong cursor size";
        return NULL;
    }
}
