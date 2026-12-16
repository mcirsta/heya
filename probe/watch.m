// Runs a command and reports its windows' on-screen state and alpha from the window server.
// usage: watch SECONDS COMMAND ARGS...   (reads no titles or pixels)
#import <AppKit/AppKit.h>
int main(int c,char**v){@autoreleasepool{
 double secs=atof(v[1]);NSTask*k=[NSTask new];k.executableURL=[NSURL fileURLWithPath:@(v[2])];
 NSMutableArray*a=[NSMutableArray new];for(int i=3;i<c;i++)[a addObject:@(v[i])];k.arguments=a;
 k.standardError=NSFileHandle.fileHandleWithNullDevice;[k launchAndReturnError:nil];
 NSDate*b=NSDate.date;NSString*last=@"";
 while(k.running&&-b.timeIntervalSinceNow<secs){@autoreleasepool{
  NSArray*l=CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionAll,0));NSMutableString*m=[NSMutableString new];
  for(NSDictionary*w in l)if([w[(id)kCGWindowOwnerPID] intValue]==k.processIdentifier&&[w[(id)kCGWindowLayer] intValue]==0){
   NSDictionary*r=w[(id)kCGWindowBounds];if([r[@"Height"] intValue]<200)continue;
   [m appendFormat:@" [%@x%@ onscreen=%d alpha=%.2f]",r[@"Width"],r[@"Height"],[w[(id)kCGWindowIsOnscreen] intValue],[w[(id)kCGWindowAlpha] doubleValue]];}
  if(![m isEqual:last]){printf("  %6.0f ms%s\n",-b.timeIntervalSinceNow*1000,m.length?m.UTF8String:" no window");fflush(stdout);last=m.copy;}
  usleep(10000);}}
 printf("  %6.0f ms end running=%d\n",-b.timeIntervalSinceNow*1000,k.running);if(k.running){[k terminate];sleep(2);if(k.running)kill(k.processIdentifier,9);}}}
