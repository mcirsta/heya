// Samples NSWindow.occlusionState for a window shown at a given alpha. Synthetic; no app data.
// usage: occl ALPHA SECONDS RAISE_AT(-1 never) ACTIVATE(0/1) COVER(0/1) BLOCK_MS
#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>
static double t0; static double now(void){return (CACurrentMediaTime()-t0)*1000;}
static int ticks;
@interface T:NSObject @end @implementation T -(void)tick:(CADisplayLink*)l{ticks++;} @end
static NSString*around(NSWindow*w){NSDictionary*d=CFBridgingRelease(CGSessionCopyCurrentDictionary());CGRect f=NSRectToCGRect(w.frame);f.origin.y=NSScreen.screens[0].frame.size.height-CGRectGetMaxY(f);double m=0;int n=0;
 for(NSDictionary*o in (NSArray*)CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenAboveWindow,(CGWindowID)w.windowNumber))){CGRect r;if([o[(id)kCGWindowAlpha] doubleValue]<=0||!CGRectMakeWithDictionaryRepresentation((CFDictionaryRef)o[(id)kCGWindowBounds],&r))continue;CGRect x=CGRectIntersection(f,r);if(CGRectIsEmpty(x))continue;n++;m=fmax(m,x.size.width*x.size.height/(f.size.width*f.size.height));}
 return [NSString stringWithFormat:@"over=%d cover=%.0f%% locked=%d asleep=%d console=%d",n,m*100,[d[@"CGSSessionScreenIsLocked"] intValue],CGDisplayIsAsleep(CGMainDisplayID()),[d[(id)kCGSessionOnConsoleKey] intValue]];}
int main(int c,char**v){@autoreleasepool{
 double alpha=atof(v[1]),secs=atof(v[2]),raise=atof(v[3]);int act=atoi(v[4]),cover=atoi(v[5]),block=atoi(v[6]);
 NSApplication*app=NSApplication.sharedApplication;[app setActivationPolicy:act?NSApplicationActivationPolicyRegular:NSApplicationActivationPolicyAccessory];
 t0=CACurrentMediaTime();
 NSRect r=NSMakeRect(300,200,500,350);
 NSWindow*w=[[NSWindow alloc]initWithContentRect:r styleMask:15 backing:NSBackingStoreBuffered defer:NO];
 w.title=@"occlusion probe";w.releasedWhenClosed=NO;
 NSWindow*top=nil;
 if(cover){top=[[NSWindow alloc]initWithContentRect:NSInsetRect(r,-60,-60) styleMask:0 backing:NSBackingStoreBuffered defer:NO];top.level=NSFloatingWindowLevel;top.opaque=YES;top.backgroundColor=NSColor.grayColor;top.releasedWhenClosed=NO;}
 T*t=[T new];CADisplayLink*link=[w.contentView displayLinkWithTarget:t selector:@selector(tick:)];
 [link addToRunLoop:NSRunLoop.mainRunLoop forMode:NSRunLoopCommonModes];
 __block int last=-1;__block double shown=0;
 void(^s)(NSString*)=^(NSString*why){int o=(w.occlusionState&NSWindowOcclusionStateVisible)!=0;if(o!=last||![why isEqual:@"sample"]){printf("  %6.0f ms (+%.0f) occl_visible=%d alpha=%.2f visible=%d active=%d key=%d ticks=%d %s %s\n",now(),shown?now()-shown:0,o,w.alphaValue,w.visible,NSApp.active,w.keyWindow,ticks,around(w).UTF8String,why.UTF8String);fflush(stdout);last=o;}};
 [NSNotificationCenter.defaultCenter addObserverForName:NSWindowDidChangeOcclusionStateNotification object:w queue:nil usingBlock:^(NSNotification*n){s(@"notification");}];
 [NSNotificationCenter.defaultCenter addObserverForName:NSApplicationDidFinishLaunchingNotification object:nil queue:nil usingBlock:^(NSNotification*n){
  w.alphaValue=alpha;if(top)[top orderFrontRegardless];s(@"before");shown=now();
  if(act){[w makeKeyAndOrderFront:nil];[NSApp activateIgnoringOtherApps:YES];}else [w orderFront:nil];
  s(@"ordered");if(block)usleep(block*1000);
  [NSTimer scheduledTimerWithTimeInterval:0.01 repeats:YES block:^(NSTimer*x){s(@"sample");}];
  if(raise>=0)dispatch_after(dispatch_time(0,raise*1e9),dispatch_get_main_queue(),^{w.alphaValue=1;s(@"alpha set to 1");});
  dispatch_after(dispatch_time(0,secs*1e9),dispatch_get_main_queue(),^{s(@"end");exit(0);});}];
 [app run];}}
