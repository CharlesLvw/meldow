// Isolated tests of the production Objective-C continuation owner. No updater,
// NSApplication, installed bundle, permissions, network, or real installer starts.
#import "update.m"
#include <assert.h>
static NSString *candidateNotes;
static NSMutableArray<NSArray<NSNumber *> *> *timingRecords;
static void captureTiming(uint32_t boundary,uint64_t now,uint64_t elapsed,uint64_t previous,uint64_t bytes) {
    [timingRecords addObject:@[@(boundary),@(now),@(elapsed),@(previous),@(bytes)]];
}
@interface TestUpdateTiming : OinkUpdateTiming
@property uint64_t clock;
@end
@implementation TestUpdateTiming
- (uint64_t)now {return _clock+=10;}
@end
static uint32_t failureCategory;
static void captureFailure(uint32_t event,uint64_t build,uint64_t size,uint32_t progress,const char *version,const char *notes) {
    if (event==8) failureCategory=progress;
}
static void captureCandidate(uint32_t event,uint64_t build,uint64_t size,uint32_t progress,const char *version,const char *notes) {
    if (event==2) {
        assert(build==2);
        candidateNotes=[NSString stringWithUTF8String:notes];
    }
}
// Every event as (kind, build, progress), for the order of what the backend is told.
static NSMutableArray<NSArray<NSNumber *> *> *reported;
static void captureEvents(uint32_t event,uint64_t build,uint64_t size,uint32_t progress,const char *version,const char *notes) {
    [reported addObject:@[@(event),@(build),@(progress)]];
}
static uint32_t dismissals;
static void captureDismissal(uint32_t event,uint64_t build,uint64_t size,uint32_t progress,const char *version,const char *notes) {
    if (event==9) dismissals++;
}
@interface ReplacedUpdateDriver : OinkUpdateDriver
@end
@implementation ReplacedUpdateDriver
- (uint64_t)currentBuild {return 2;}
@end
@interface TestUpdateState : NSObject
@end
@implementation TestUpdateState
- (SPUUserUpdateStage)stage {return SPUUserUpdateStageNotDownloaded;}
@end
@interface CachedUpdateState : TestUpdateState
@end
@implementation CachedUpdateState
- (SPUUserUpdateStage)stage {return SPUUserUpdateStageInstalling;}
@end
@interface TestUpdater : NSObject
@property BOOL sessionInProgress;
@property BOOL canCheckForUpdates;
@property NSUInteger checks;
@end
@implementation TestUpdater
- (void)checkForUpdates {
    // Sparkle ignores this call until its previous driver has finished cleanup.
    if (!_canCheckForUpdates || _sessionInProgress) return;
    _checks++; self.sessionInProgress=YES; self.canCheckForUpdates=NO;
}
@end
static void mainQueueTurn(void) {
    __block BOOL done=NO;
    CFRunLoopRef loop=CFRunLoopGetCurrent();
    dispatch_async(dispatch_get_main_queue(), ^{done=YES;CFRunLoopStop(loop);});
    while (!done) CFRunLoopRun();
}
int main(void) {
    @autoreleasepool {
        OinkUpdateDriver *stableDriver=[OinkUpdateDriver new];
        SPUUpdater *stableUpdater=(SPUUpdater *)[TestUpdater new];
        assert([stableDriver feedURLStringForUpdater:stableUpdater]==nil);
        stableDriver.signedFeed=@"https://updates.example.test/mac/v1/meldow-mac-1/stable/appcast.xml";
        assert([[stableDriver feedURLStringForUpdater:stableUpdater] isEqualToString:stableDriver.signedFeed]);
        assert([stableDriver allowedChannelsForUpdater:stableUpdater].count==0);
        // Sparkle wraps URLSession failures in SUDownloadError before showing
        // them to our driver. A TLS failure must stay Network across the bridge.
        owner=[OinkUpdateDriver new];owner.callback=captureFailure;
        NSError *tls=[NSError errorWithDomain:NSURLErrorDomain code:NSURLErrorSecureConnectionFailed userInfo:nil];
        NSError *download=[NSError errorWithDomain:SUSparkleErrorDomain code:SUDownloadError userInfo:@{NSUnderlyingErrorKey:tls}];
        __block BOOL errorAcknowledged=NO;
        [owner showUpdaterError:download acknowledgement:^{errorAcknowledged=YES;}];
        assert(errorAcknowledged && failureCategory==1);
        [owner showUpdaterError:tls acknowledgement:^{}];
        assert(failureCategory==1);
        NSError *signature=[NSError errorWithDomain:SUSparkleErrorDomain code:SUValidationError userInfo:nil];
        [owner showUpdaterError:signature acknowledgement:^{}];
        assert(failureCategory==2);
        NSError *invalidDownload=[NSError errorWithDomain:SUSparkleErrorDomain code:SUDownloadError userInfo:@{NSUnderlyingErrorKey:signature}];
        [owner showUpdaterError:invalidDownload acknowledgement:^{}];
        assert(failureCategory==2); // A download wrapper alone is not Network.
        [owner showUpdaterError:[NSError errorWithDomain:SUSparkleErrorDomain code:SUDownloadError userInfo:nil] acknowledgement:^{}];
        assert(failureCategory==2);
        // A failed look at the feed arrives in two download wrappers. That is
        // the error of a real TLS failure, which was reported as Signature.
        NSError *temporary=[NSError errorWithDomain:SUSparkleErrorDomain code:SUDownloadError userInfo:@{NSUnderlyingErrorKey:tls}];
        NSError *feed=[NSError errorWithDomain:SUSparkleErrorDomain code:SUDownloadError userInfo:@{NSUnderlyingErrorKey:temporary}];
        failureCategory=0;
        [owner showUpdaterError:feed acknowledgement:^{}];
        assert(failureCategory==1);
        NSError *invalidFeed=[NSError errorWithDomain:SUSparkleErrorDomain code:SUDownloadError userInfo:@{NSUnderlyingErrorKey:invalidDownload}];
        [owner showUpdaterError:invalidFeed acknowledgement:^{}];
        assert(failureCategory==2); // Two wrappers alone are not Network either.
        // Only a download wrapper is looked into: a network error below any
        // other error does not make that one a network failure.
        NSError *refused=[NSError errorWithDomain:SUSparkleErrorDomain code:SUValidationError userInfo:@{NSUnderlyingErrorKey:tls}];
        [owner showUpdaterError:refused acknowledgement:^{}];
        assert(failureCategory==2);
        [owner showUpdaterError:[NSError errorWithDomain:SUSparkleErrorDomain code:SUDownloadError userInfo:@{NSUnderlyingErrorKey:@"text"}] acknowledgement:^{}];
        assert(failureCategory==2);

        // A check that finds nothing is a failure only when this system cannot
        // run the offered version. A build newer than the feed is up to date.
        failureCategory=0;
        for (NSNumber *reason in @[@(SPUNoUpdateFoundReasonOnLatestVersion),@(SPUNoUpdateFoundReasonOnNewerThanLatestVersion)]) {
            NSError *nothing=[NSError errorWithDomain:SUSparkleErrorDomain code:SUNoUpdateError userInfo:@{SPUNoUpdateFoundReasonKey:reason}];
            [owner showUpdateNotFoundWithError:nothing acknowledgement:^{}];
            assert(failureCategory==0);
        }
        for (NSNumber *reason in @[@(SPUNoUpdateFoundReasonSystemIsTooOld),@(SPUNoUpdateFoundReasonSystemIsTooNew),@(SPUNoUpdateFoundReasonUnknown)]) {
            failureCategory=0;
            NSError *nothing=[NSError errorWithDomain:SUSparkleErrorDomain code:SUNoUpdateError userInfo:@{SPUNoUpdateFoundReasonKey:reason}];
            [owner showUpdateNotFoundWithError:nothing acknowledgement:^{}];
            assert(failureCategory==4);
        }

        // Public legacy initializer is sufficient for an isolated parsed-item
        // fixture; no updater or application state resolver starts here.
        NSDictionary *notes=@{@"zh-Hans":@"修复问题。",@"en":@"Fix a problem.",@"fr":@"Essai",@"de":@"Probe",@"es-MX":@"Prueba"};
        NSString *json=[[NSString alloc] initWithData:[NSJSONSerialization dataWithJSONObject:notes options:0 error:NULL] encoding:NSUTF8StringEncoding];
        NSMutableDictionary *properties=[@{@"sparkle:version":@"2",@"sparkle:shortVersionString":@"1.0.1",
            @"enclosure":@{@"url":@"https://example.test/update.dmg",@"length":@"2"},
            @"description":@{@"content":@"Only one locale chosen by Sparkle",@"format":@"plain-text"},
            @"meldow:releaseNotes":json} mutableCopy];
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        SUAppcastItem *item=[[SUAppcastItem alloc] initWithDictionary:properties];
#pragma clang diagnostic pop
        assert(item);
        // A local replacement can leave Sparkle's cached candidate at the
        // running build. It must be dismissed before publishing availability.
        ReplacedUpdateDriver *replaced=[ReplacedUpdateDriver new];
        replaced.callback=captureCandidate;
        __block int obsoleteReply=-1;
        [replaced showUpdateFoundWithAppcastItem:item state:(SPUUserUpdateState *)[TestUpdateState new]
            reply:^(SPUUserUpdateChoice choice) {obsoleteReply=(int)choice;}];
        assert(obsoleteReply==SPUUserUpdateChoiceDismiss);
        assert(candidateNotes==nil && replaced.found==nil && replaced.ready==nil && !replaced.armed);
        obsoleteReply=-1;
        [replaced showUpdateFoundWithAppcastItem:item state:(SPUUserUpdateState *)[CachedUpdateState new]
            reply:^(SPUUserUpdateChoice choice) {obsoleteReply=(int)choice;}];
        assert(obsoleteReply==SPUUserUpdateChoiceDismiss);
        assert(candidateNotes==nil && replaced.ready==nil && !replaced.armed);

        // Fake Sparkle callbacks and a deterministic monotonic clock exercise
        // the production logger, without an updater, download or real install.
        TestUpdater *timingUpdater=[TestUpdater new];
        timingRecords=[NSMutableArray new];
        owner=[OinkUpdateDriver new];owner.timing=[TestUpdateTiming new];owner.timing.callback=captureTiming;
        [owner showDownloadInitiatedWithCancellation:^{}];
        [owner.timing boundary:OinkDownloadStarted bytes:0];
        [owner showDownloadDidReceiveExpectedContentLength:100]; // Log received bytes, not the estimate.
        [owner showDownloadDidReceiveDataOfLength:12];
        [owner showDownloadDidReceiveDataOfLength:8];
        for (int repeat=0;repeat<2;repeat++) [owner updater:(SPUUpdater *)timingUpdater didDownloadUpdate:item];
        for (int repeat=0;repeat<2;repeat++) [owner updater:(SPUUpdater *)timingUpdater willExtractUpdate:item];
        for (int repeat=0;repeat<2;repeat++) [owner showDownloadDidStartExtractingUpdate];
        for (int repeat=0;repeat<2;repeat++) [owner updater:(SPUUpdater *)timingUpdater didExtractUpdate:item];
        [owner showExtractionReceivedProgress:0.5];
        [owner showExtractionReceivedProgress:1.0];
        [owner showExtractionReceivedProgress:1.0];
        [owner showExtractionReceivedProgress:1.1];
        __block BOOL installed=NO;
        for (int repeat=0;repeat<2;repeat++) [owner showReadyToInstallAndRelaunch:^(SPUUserUpdateChoice choice) {installed=choice==SPUUserUpdateChoiceInstall;}];
        for (int repeat=0;repeat<2;repeat++) oink_update_timing(OinkInstallClicked);
        for (int repeat=0;repeat<2;repeat++) oink_update_timing(OinkQuiesceDone);
        assert(oink_update_install() && installed);
        assert(!oink_update_install());
        for (int repeat=0;repeat<2;repeat++) [owner updater:(SPUUpdater *)timingUpdater willInstallUpdate:item];
        for (int repeat=0;repeat<2;repeat++) [owner updaterWillRelaunchApplication:(SPUUpdater *)timingUpdater];
        NSArray *boundaries=@[@1,@2,@9,@3,@10,@4,@5,@6,@7,@8,@11,@12];
        assert(timingRecords.count==boundaries.count);
        for (NSUInteger i=0;i<boundaries.count;i++) {
            NSArray<NSNumber *> *record=timingRecords[i];
            assert([record[0] isEqual:boundaries[i]]);
            assert(record[1].unsignedLongLongValue==(i+1)*10);
            assert(record[2].unsignedLongLongValue==i*10);
            assert(record[3].unsignedLongLongValue==(i==0?0:10));
            assert(record[4].unsignedLongLongValue==(i==1?20:0));
        }
        [owner showDownloadInitiatedWithCancellation:^{}]; // New attempt resets dedup and elapsed.
        assert(timingRecords.lastObject[2].unsignedLongLongValue==0);
        [owner.timing reset];
        [owner showReadyToInstallAndRelaunch:^(SPUUserUpdateChoice choice) {}];
        assert(timingRecords.lastObject[2].unsignedLongLongValue==UINT64_MAX); // Cached resume has no start.

        owner=[OinkUpdateDriver new];owner.callback=captureCandidate;
        [owner showUpdateFoundWithAppcastItem:item state:(SPUUserUpdateState *)[TestUpdateState new] reply:^(SPUUserUpdateChoice choice) {}];
        assert([[NSJSONSerialization JSONObjectWithData:[candidateNotes dataUsingEncoding:NSUTF8StringEncoding] options:0 error:NULL] isEqual:notes]);
        [properties removeObjectForKey:@"meldow:releaseNotes"];
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        item=[[SUAppcastItem alloc] initWithDictionary:properties];
#pragma clang diagnostic pop
        [owner showUpdateFoundWithAppcastItem:item state:(SPUUserUpdateState *)[TestUpdateState new] reply:^(SPUUserUpdateChoice choice) {}];
        assert([candidateNotes isEqualToString:@""]); // Rust rejects missing notes metadata; no localized fallback.

        owner=[OinkUpdateDriver new];
        assert(oink_update_quit_allowed());
        assert(!oink_update_install());
        __block int reply=-1;
        [owner showReadyToInstallAndRelaunch:^(SPUUserUpdateChoice choice) {reply=(int)choice;}];
        assert(!oink_update_quit_allowed());
        oink_update_cancel();
        assert(reply==SPUUserUpdateChoiceSkip);
        assert(!oink_update_quit_allowed()); // Cancellation request is not ACK.
        assert(!oink_update_install());
        [owner dismissUpdateInstallation];
        assert(oink_update_quit_allowed());

        owner=[OinkUpdateDriver new];
        TestUpdater *updater=[TestUpdater new]; updater.sessionInProgress=YES;
        owner.updater=(SPUUpdater *)updater;
        __block BOOL acknowledged=NO;
        NSError *error=[NSError errorWithDomain:SUSparkleErrorDomain code:SUValidationError userInfo:nil];
        [owner showUpdaterError:error acknowledgement:^{acknowledged=YES;}];
        assert(acknowledged); // Error acknowledgement precedes asynchronous cleanup.
        oink_update_check(); oink_update_check();
        assert(updater.checks==0);
        [owner dismissUpdateInstallation];
        // Sparkle's scheduling probe clears readiness before session state,
        // without a didFinishUpdateCycle callback. Never reenter its KVO setter.
        updater.canCheckForUpdates=YES;
        assert(updater.checks==0);
        updater.sessionInProgress=NO;
        mainQueueTurn();
        assert(updater.checks==1); // One pending user intent survives the old driver's cleanup.

        owner=[OinkUpdateDriver new];
        updater=[TestUpdater new]; updater.sessionInProgress=YES;
        owner.updater=(SPUUpdater *)updater;
        oink_update_check();
        updater.sessionInProgress=NO; updater.canCheckForUpdates=YES;
        // A completed update cycle immediately starts the scheduling probe.
        // Its next readiness notification, rather than an artificial delay,
        // delivers the original Check after both callbacks have unwound.
        updater.canCheckForUpdates=NO; updater.sessionInProgress=YES;
        mainQueueTurn();
        assert(updater.checks==0 && owner.checkPending);
        updater.canCheckForUpdates=YES; updater.sessionInProgress=NO;
        mainQueueTurn();
        assert(updater.checks==1 && !owner.checkPending);

        owner=[OinkUpdateDriver new];
        updater=[TestUpdater new]; updater.sessionInProgress=YES;
        owner.updater=(SPUUpdater *)updater;
        oink_update_check(); oink_update_cancel();
        updater.canCheckForUpdates=YES; updater.sessionInProgress=NO;
        mainQueueTurn();
        assert(updater.checks==0); // Cancel withdraws the queued check too.

        owner=[OinkUpdateDriver new];
        updater=[TestUpdater new]; updater.sessionInProgress=YES;
        owner.updater=(SPUUpdater *)updater;
        oink_update_check();
        updater.canCheckForUpdates=YES; updater.sessionInProgress=NO;
        oink_update_cancel();
        mainQueueTurn();
        assert(updater.checks==0); // Cancellation also wins after notification.

        owner=[OinkUpdateDriver new];
        updater=[TestUpdater new]; updater.sessionInProgress=YES;
        owner.updater=(SPUUpdater *)updater;
        oink_update_check();
        NSError *notFound=[NSError errorWithDomain:SUSparkleErrorDomain code:SUNoUpdateError
            userInfo:@{SPUNoUpdateFoundReasonKey:@(SPUNoUpdateFoundReasonOnLatestVersion)}];
        acknowledged=NO;
        [owner showUpdateNotFoundWithError:notFound acknowledgement:^{acknowledged=YES;}];
        assert(acknowledged);
        updater.canCheckForUpdates=YES; updater.sessionInProgress=NO;
        mainQueueTurn();
        assert(updater.checks==0); // A result from the active check satisfies the request.
        oink_update_check();
        assert(updater.checks==1); // A later explicit check can immediately start anew.

        // An offer that nobody has taken holds the session open. A new check
        // gives it back and runs once Sparkle has closed that session, whose
        // end is not reported: the check is still running.
        owner=[OinkUpdateDriver new];owner.callback=captureDismissal;
        updater=[TestUpdater new]; updater.sessionInProgress=YES;
        owner.updater=(SPUUpdater *)updater; reply=-1;
        [owner showUpdateFoundWithAppcastItem:item state:(SPUUserUpdateState *)[TestUpdateState new]
            reply:^(SPUUserUpdateChoice choice) {reply=(int)choice;}];
        assert(owner.found!=nil);
        oink_update_check();
        assert(reply==SPUUserUpdateChoiceDismiss && owner.found==nil && updater.checks==0);
        [owner dismissUpdateInstallation];
        assert(dismissals==0);
        updater.canCheckForUpdates=YES; updater.sessionInProgress=NO;
        mainQueueTurn();
        assert(updater.checks==1 && !owner.checkPending);
        [owner dismissUpdateInstallation];
        assert(dismissals==1);

        // A download takes the offer that is held.
        owner=[OinkUpdateDriver new];owner.callback=captureEvents;reported=[NSMutableArray new];
        updater=[TestUpdater new]; updater.sessionInProgress=YES;
        owner.updater=(SPUUpdater *)updater; reply=-1;
        [owner showUpdateFoundWithAppcastItem:item state:(SPUUserUpdateState *)[TestUpdateState new]
            reply:^(SPUUserUpdateChoice choice) {reply=(int)choice;}];
        assert([reported isEqual:(@[@[@2,@2,@0]])]); // Nobody was waiting for this offer.
        oink_update_download(false);
        assert(reply==SPUUserUpdateChoiceInstall && owner.found==nil && updater.checks==0);
        oink_update_download(false); // Nothing is held any more.
        assert(updater.checks==0);

        // An offer can be days old. A download that looks again gives it back,
        // checks without announcing a check, and reports the version found
        // then as taken. The backend downloads that one: here a newer build.
        NSMutableDictionary *newerProperties=[properties mutableCopy];
        newerProperties[@"sparkle:version"]=@"3"; newerProperties[@"sparkle:shortVersionString"]=@"1.0.2";
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        SUAppcastItem *newer=[[SUAppcastItem alloc] initWithDictionary:newerProperties];
#pragma clang diagnostic pop
        assert(newer);
        owner=[OinkUpdateDriver new];owner.callback=captureEvents;reported=[NSMutableArray new];
        updater=[TestUpdater new]; updater.sessionInProgress=YES;
        owner.updater=(SPUUpdater *)updater; reply=-1;
        [owner showUpdateFoundWithAppcastItem:item state:(SPUUserUpdateState *)[TestUpdateState new]
            reply:^(SPUUserUpdateChoice choice) {reply=(int)choice;}];
        oink_update_download(true);
        assert(reply==SPUUserUpdateChoiceDismiss && owner.found==nil && owner.takeNext && updater.checks==0);
        [owner dismissUpdateInstallation]; // Sparkle closes the session of the old offer.
        updater.canCheckForUpdates=YES; updater.sessionInProgress=NO;
        mainQueueTurn();
        assert(updater.checks==1 && owner.takeNext);
        [owner showUserInitiatedUpdateCheckWithCancellation:^{}];
        assert([reported isEqual:(@[@[@2,@2,@0]])]); // Neither a dismissal nor a check was reported.
        __block int taken=-1;
        [owner showUpdateFoundWithAppcastItem:newer state:(SPUUserUpdateState *)[TestUpdateState new]
            reply:^(SPUUserUpdateChoice choice) {taken=(int)choice;}];
        assert([reported isEqual:(@[@[@2,@2,@0],@[@2,@3,@1]])]);
        assert(taken==-1 && owner.found!=nil && !owner.takeNext); // The backend answers, once it has the notes.
        oink_update_download(false);
        assert(taken==SPUUserUpdateChoiceInstall);
        // The offer after that waits for the person again.
        [owner showUpdateFoundWithAppcastItem:newer state:(SPUUserUpdateState *)[TestUpdateState new] reply:^(SPUUserUpdateChoice choice) {}];
        assert([reported.lastObject isEqual:(@[@2,@3,@0])]);

        // A look that finds nothing, fails or is cancelled ends the wait: a
        // later offer is not downloaded by itself.
        for (int outcome=0;outcome<3;outcome++) {
            owner=[OinkUpdateDriver new];owner.callback=captureEvents;reported=[NSMutableArray new];
            updater=[TestUpdater new]; updater.sessionInProgress=YES;
            owner.updater=(SPUUpdater *)updater;
            [owner showUpdateFoundWithAppcastItem:item state:(SPUUserUpdateState *)[TestUpdateState new] reply:^(SPUUserUpdateChoice choice) {}];
            oink_update_download(true);
            [owner dismissUpdateInstallation];
            if (outcome==2) {
                // Before the check has started: it is withdrawn too. Sparkle has
                // closed its session, so the driver reports the end itself.
                oink_update_cancel();
                assert([reported.lastObject isEqual:(@[@9,@2,@0])]);
                updater.canCheckForUpdates=YES; updater.sessionInProgress=NO;
                mainQueueTurn();
                assert(updater.checks==0 && !owner.takeNext && reported.count==2);
            } else {
                updater.canCheckForUpdates=YES; updater.sessionInProgress=NO;
                mainQueueTurn();
                assert(updater.checks==1);
                [owner showUserInitiatedUpdateCheckWithCancellation:^{}];
                if (outcome==0) [owner showUpdateNotFoundWithError:notFound acknowledgement:^{}];
                else [owner showUpdaterError:tls acknowledgement:^{}];
                assert(!owner.takeNext);
                assert([reported.lastObject isEqual:(outcome==0?(@[@0,@2,@4]):(@[@8,@2,@1]))]);
            }
            [owner showUpdateFoundWithAppcastItem:newer state:(SPUUserUpdateState *)[TestUpdateState new] reply:^(SPUUserUpdateChoice choice) {}];
            assert([reported.lastObject isEqual:(@[@2,@3,@0])]);
        }
        // An offer that Sparkle withdraws by itself ends the wait as well.
        owner=[OinkUpdateDriver new];owner.callback=captureEvents;reported=[NSMutableArray new];
        owner.takeNext=YES;
        [owner dismissUpdateInstallation];
        assert(!owner.takeNext && [reported isEqual:(@[@[@9,@0,@0]])]);
        // A check that waits for Sparkle and is cancelled reports its own end.
        // Sparkle says nothing more about it, and the backend showed a check.
        owner=[OinkUpdateDriver new];owner.callback=captureEvents;reported=[NSMutableArray new];
        updater=[TestUpdater new]; updater.sessionInProgress=YES;
        owner.updater=(SPUUpdater *)updater;
        oink_update_check();
        assert(owner.checkPending && reported.count==0);
        oink_update_cancel();
        assert(!owner.checkPending && [reported isEqual:(@[@[@9,@0,@0]])]);
        updater.canCheckForUpdates=YES; updater.sessionInProgress=NO;
        mainQueueTurn();
        assert(updater.checks==0 && reported.count==1);
        // While a package is unpacked, Sparkle reports the end of the
        // cancelled update, so the driver adds nothing of its own.
        owner=[OinkUpdateDriver new];owner.callback=captureEvents;
        updater=[TestUpdater new]; updater.sessionInProgress=YES;
        owner.updater=(SPUUpdater *)updater;
        [owner showDownloadDidStartExtractingUpdate];
        oink_update_check();
        reported=[NSMutableArray new];
        oink_update_cancel();
        assert(!owner.checkPending && reported.count==0);
        [owner dismissUpdateInstallation];
        assert([reported isEqual:(@[@[@9,@0,@0]])]);

        owner=[OinkUpdateDriver new]; reply=-1;
        [owner showDownloadDidStartExtractingUpdate];
        oink_update_preferences(false); // Checks off/deferral path.
        assert(!oink_update_quit_allowed());
        [owner showReadyToInstallAndRelaunch:^(SPUUserUpdateChoice choice) {reply=(int)choice;}];
        assert(reply==SPUUserUpdateChoiceSkip);
        assert(!oink_update_quit_allowed());
        [owner dismissUpdateInstallation];
        assert(oink_update_quit_allowed());

        owner=[OinkUpdateDriver new]; reply=-1;
        [owner showReadyToInstallAndRelaunch:^(SPUUserUpdateChoice choice) {reply=(int)choice;}];
        assert(oink_update_install());
        assert(reply==SPUUserUpdateChoiceInstall);
        assert(![owner respondsToSelector:@selector(updater:shouldPostponeRelaunchForUpdate:untilInvokingBlock:)]) ;
        assert(!oink_update_install()); // Continuation consumed exactly once.
        assert(!oink_update_quit_allowed());
        [owner dismissUpdateInstallation];
        assert(oink_update_quit_allowed());
    }
    return 0;
}
