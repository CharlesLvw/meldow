// Throwaway: a second monitor for this Mac, as long as this program runs. It is not one of Meldow's own.
#import <Cocoa/Cocoa.h>

@interface CGVirtualDisplayDescriptor : NSObject
@property (retain, nonatomic) dispatch_queue_t queue;
@property (retain, nonatomic) NSString *name;
@property (nonatomic) unsigned int maxPixelsHigh;
@property (nonatomic) unsigned int maxPixelsWide;
@property (nonatomic) CGSize sizeInMillimeters;
@property (nonatomic) unsigned int serialNum;
@property (nonatomic) unsigned int productID;
@property (nonatomic) unsigned int vendorID;
@end
@interface CGVirtualDisplayMode : NSObject
- (instancetype)initWithWidth:(NSUInteger)width height:(NSUInteger)height refreshRate:(CGFloat)refreshRate;
@end
@interface CGVirtualDisplaySettings : NSObject
@property (retain, nonatomic) NSArray *modes;
@property (nonatomic) unsigned int hiDPI;
@end
@interface CGVirtualDisplay : NSObject
@property (readonly, nonatomic) CGDirectDisplayID displayID;
- (instancetype)initWithDescriptor:(CGVirtualDisplayDescriptor *)descriptor;
- (BOOL)applySettings:(CGVirtualDisplaySettings *)settings;
@end

static CGVirtualDisplay *display;

// monitor place <x> <y>: puts that monitor there. A process cannot move its own.
static int place(int x, int y) {
    CGDirectDisplayID all[8];
    uint32_t count = 0;
    CGGetOnlineDisplayList(8, all, &count);
    for (uint32_t n = 0; n < count; n++) {
        if (CGDisplayVendorNumber(all[n]) != 0x10ac || CGDisplaySerialNumber(all[n]) != 7) continue;
        CGDisplayConfigRef configuration = NULL;
        CGError a = CGBeginDisplayConfiguration(&configuration);
        CGError b = CGConfigureDisplayOrigin(configuration, all[n], x, y);
        CGError c = CGCompleteDisplayConfiguration(configuration, kCGConfigureForSession);
        CGRect r = CGDisplayBounds(all[n]);
        printf("placed: %d %d %d, now at %.0f,%.0f\n", a, b, c, r.origin.x, r.origin.y);
        return 0;
    }
    printf("there is no such monitor\n");
    return 1;
}

int main(int argc, const char **argv) {
    if (argc == 4) return place(atoi(argv[2]), atoi(argv[3]));
    @autoreleasepool {
        CGVirtualDisplayDescriptor *descriptor = [NSClassFromString(@"CGVirtualDisplayDescriptor") new];
        descriptor.queue = dispatch_queue_create("monitor", DISPATCH_QUEUE_SERIAL);
        descriptor.name = @"Office Monitor";
        descriptor.maxPixelsWide = 1600;
        descriptor.maxPixelsHigh = 900;
        descriptor.sizeInMillimeters = CGSizeMake(1600 * 25.4 / 110, 900 * 25.4 / 110);
        descriptor.vendorID = 0x10ac;
        descriptor.productID = 0x4101;
        descriptor.serialNum = 7;
        display = [[NSClassFromString(@"CGVirtualDisplay") alloc] initWithDescriptor:descriptor];
        CGVirtualDisplaySettings *settings = [NSClassFromString(@"CGVirtualDisplaySettings") new];
        settings.modes = @[ [[NSClassFromString(@"CGVirtualDisplayMode") alloc] initWithWidth:1600 height:900 refreshRate:60] ];
        BOOL done = display && [display applySettings:settings];
        printf("   a second monitor: %d %u\n", done, display.displayID);
        fflush(stdout);
        if (!done) return 1;
    }
    dispatch_main();
}
