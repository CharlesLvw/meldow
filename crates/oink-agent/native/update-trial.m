// A small application that the real Sparkle updates through the production
// driver. It stands in for the backend's side of an update: what the backend
// does on each event of the driver, and how its application loop ends. Each
// part names the backend function that it follows. Keep the two in step.
// build-support/update/sparkle-trial.py builds it, serves a signed feed on the
// loopback address and runs the scenarios.
#import "update.m"

static NSString *directory; // holds the application, the scenario and the record
static NSDictionary *scenario;
static uint64_t build;
static BOOL approved, stopping, terminationWaiting, cancelled, checkedAgain;

static void record(NSString *line) {
    static NSDate *started; if (!started) started=[NSDate date];
    NSString *text=[NSString stringWithFormat:@"%llu %5.0f %@\n",build,-started.timeIntervalSinceNow*1000,line];
    NSString *path=[directory stringByAppendingPathComponent:@"events.log"];
    NSFileHandle *file=[NSFileHandle fileHandleForWritingAtPath:path];
    if (!file) {[text writeToFile:path atomically:NO encoding:NSUTF8StringEncoding error:NULL];return;}
    [file seekToEndOfFile];[file writeData:[text dataUsingEncoding:NSUTF8StringEncoding]];[file closeFile];
}
// backend::macos::stop_loop
static void stopLoop(void) {
    if (terminationWaiting) {
        terminationWaiting=NO; record(@"answers the quit request");
        [NSApp replyToApplicationShouldTerminate:YES]; return;
    }
    record(@"stops its loop");
    [NSApp stop:nil];
    [NSApp postEvent:[NSEvent otherEventWithType:NSEventTypeApplicationDefined location:NSZeroPoint modifierFlags:0
        timestamp:0 windowNumber:0 context:nil subtype:0 data1:0 data2:0] atStart:YES];
}
// Node::request_stop, and the host worker that shuts down and then stops the loop.
static void requestStop(void) {
    if (stopping) return;
    stopping=YES;
    int64_t shutdown=[scenario[@"shutdown_ms"] longLongValue]*NSEC_PER_MSEC;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW,shutdown),dispatch_get_global_queue(QOS_CLASS_DEFAULT,0),^{
        dispatch_async(dispatch_get_main_queue(),^{stopLoop();});
    });
}
static void waitForFile(NSString *name,void (^then)(void)) {
    if ([NSFileManager.defaultManager fileExistsAtPath:[directory stringByAppendingPathComponent:name]]) {then();return;}
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW,100*NSEC_PER_MSEC),dispatch_get_main_queue(),^{waitForFile(name,then);});
}
static void timing(uint32_t boundary,uint64_t now,uint64_t elapsed,uint64_t previous,uint64_t bytes) {}
// update::native::event
static void event(uint32_t kind,uint64_t offered,uint64_t size,uint32_t progress,const char *version,const char *notes) {
    if (kind!=3 && kind!=4) record([NSString stringWithFormat:@"event %u build %llu progress %u",kind,offered,progress]);
    if (kind==2) {
        [@"" writeToFile:[directory stringByAppendingPathComponent:[NSString stringWithFormat:@"offered-%llu",offered]]
            atomically:YES encoding:NSUTF8StringEncoding error:NULL];
        if (progress==1) {dispatch_async(dispatch_get_main_queue(),^{oink_update_download(false);});return;}
        // The person clicks Download: at once, or long after the offer appeared.
        // "cancel": they also click Cancel right after it, before the look at
        // the feed has started, and later check and download again.
        BOOL cancels=[scenario[@"download"] isEqual:@"cancel"] && !cancelled;
        if (cancels || [scenario[@"download"] isEqual:@"again"]) {
            waitForFile(@"download-again",^{
                record(@"downloads after a new look");oink_update_download(true);
                if (cancels) dispatch_async(dispatch_get_main_queue(),^{cancelled=YES;record(@"cancels");oink_update_cancel();});
            });
        } else {
            dispatch_async(dispatch_get_main_queue(),^{oink_update_download(false);});
        }
    }
    // The backend leaves its download on this event. Without it the person
    // could do nothing more; with it they check again.
    if (kind==9 && cancelled && !checkedAgain) {
        checkedAgain=YES;
        dispatch_async(dispatch_get_main_queue(),^{record(@"checks again");oink_update_check();});
    }
    // update::install_candidate: the approval, then the answer to Sparkle.
    if (kind==5) dispatch_async(dispatch_get_main_queue(),^{
        approved=YES;
        if (!oink_update_install()) record(@"installation was refused");
    });
    // update::installer_waits
    if (kind==6 && approved && [scenario[@"self_stop"] boolValue]) {record(@"stops for the installer");requestStop();}
}
@interface Trial : NSObject <NSApplicationDelegate>
@end
@implementation Trial
- (void)applicationDidFinishLaunching:(NSNotification *)notification {
    record(@"launched");
    [@"" writeToFile:[directory stringByAppendingPathComponent:[NSString stringWithFormat:@"launched-%llu",build]]
        atomically:YES encoding:NSUTF8StringEncoding error:NULL];
    if (build!=[scenario[@"from"] unsignedLongLongValue]) {
        // The installed version: nothing more to show.
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW,NSEC_PER_SEC),dispatch_get_main_queue(),^{exit(0);});
        return;
    }
    if ([scenario[@"lose_quit_request"] boolValue]) {
        // The request of Sparkle's helper has no effect, as if it had never been sent.
        [NSAppleEventManager.sharedAppleEventManager setEventHandler:self andSelector:@selector(lost:reply:)
            forEventClass:kCoreEventClass andEventID:kAEQuitApplication];
    }
    // oink_update_start, with the feed of this trial.
    owner=[OinkUpdateDriver new];owner.callback=event;owner.timing.callback=timing;
    owner.signedFeed=scenario[@"feed"];
    owner.updater=[[SPUUpdater alloc] initWithHostBundle:NSBundle.mainBundle applicationBundle:NSBundle.mainBundle userDriver:owner delegate:owner];
    owner.updater.automaticallyDownloadsUpdates=NO;
    owner.updater.automaticallyChecksForUpdates=NO;
    NSError *error=nil;
    if (![owner.updater startUpdater:&error]) {record([NSString stringWithFormat:@"updater did not start: %@",error]);exit(2);}
    oink_update_check();
}
- (void)lost:(NSAppleEventDescriptor *)request reply:(NSAppleEventDescriptor *)reply {record(@"quit request lost");}
// backend::macos::should_terminate
- (NSApplicationTerminateReply)applicationShouldTerminate:(NSApplication *)application {
    if (approved) {
        record(@"quit request for the approved installation");
        terminationWaiting=YES; requestStop();
        return NSTerminateLater;
    }
    record(@"quit request without an installation");
    return NSTerminateCancel;
}
@end
int main(void) {
    @autoreleasepool {
        directory=NSBundle.mainBundle.bundlePath.stringByDeletingLastPathComponent;
        build=[NSBundle.mainBundle.infoDictionary[@"CFBundleVersion"] longLongValue];
        NSData *data=[NSData dataWithContentsOfFile:[directory stringByAppendingPathComponent:@"trial.json"]];
        scenario=data?[NSJSONSerialization JSONObjectWithData:data options:0 error:NULL]:@{};
        NSApplication *application=NSApplication.sharedApplication;
        Trial *trial=[Trial new];
        application.delegate=trial;
        [application run];
        record(@"loop returned");
    }
    return 0;
}
