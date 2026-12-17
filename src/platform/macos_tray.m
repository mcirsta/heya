// Heya's menu bar icon, its life without a window, and its login item. All but
// heya_login_item runs on the main thread.
#import <AppKit/AppKit.h>
#import <CoreServices/CoreServices.h>
#import <ServiceManagement/ServiceManagement.h>
#include <stdint.h>

typedef void (*HeyaMenuFill)(void *);
typedef void (*HeyaMenuChoose)(uint32_t);

@interface HeyaStatusMenu : NSObject <NSMenuDelegate>
@property (nonatomic, strong) NSStatusItem *item;
@property (nonatomic, assign) HeyaMenuFill fill;
@property (nonatomic, assign) HeyaMenuChoose choose;
@end

static HeyaStatusMenu *status;

@implementation HeyaStatusMenu
// Built each time it opens: a notification pause may have ended.
- (void)menuNeedsUpdate:(NSMenu *)menu {
    [menu removeAllItems];
    self.fill((__bridge void *)menu);
}
- (void)chosen:(NSMenuItem *)item {
    self.choose((uint32_t)item.tag);
}
@end

// Adds the icon or updates it. `png` is drawn for a Retina menu bar.
int heya_status_item_show(const uint8_t *png, size_t length, const char *tooltip,
                          HeyaMenuFill fill, HeyaMenuChoose choose) {
    NSCAssert(NSThread.isMainThread, @"AppKit requires the main thread");
    @autoreleasepool {
        NSImage *image = [[NSImage alloc] initWithData:[NSData dataWithBytes:png length:length]];
        if (!image) return 0;
        image.size = NSMakeSize(18, 18);
        if (!status) {
            NSStatusItem *item =
                [NSStatusBar.systemStatusBar statusItemWithLength:NSSquareStatusItemLength];
            if (!item.button) return 0;
            status = [HeyaStatusMenu new];
            status.item = item;
            status.fill = fill;
            status.choose = choose;
            NSMenu *menu = [NSMenu new];
            menu.autoenablesItems = NO;
            menu.delegate = status;
            item.menu = menu;
        }
        NSString *text = [NSString stringWithUTF8String:tooltip];
        status.item.button.image = image;
        status.item.button.toolTip = text;
        status.item.button.accessibilityLabel = text;
        return 1;
    }
}

void heya_status_item_remove(void) {
    NSCAssert(NSThread.isMainThread, @"AppKit requires the main thread");
    if (!status) return;
    [NSStatusBar.systemStatusBar removeStatusItem:status.item];
    status = nil;
}

// Adds an item that chooses `command`, or a note for 0.
void heya_status_menu_item(void *menu, uint32_t command, const char *title) {
    NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:[NSString stringWithUTF8String:title]
                                                  action:command ? @selector(chosen:) : nil
                                           keyEquivalent:@""];
    item.target = status;
    item.tag = command;
    item.enabled = command != 0;
    [(__bridge NSMenu *)menu addItem:item];
}

void heya_status_menu_separator(void *menu) {
    [(__bridge NSMenu *)menu addItem:NSMenuItem.separatorItem];
}

// The returned submenu belongs to `menu`.
void *heya_status_menu_submenu(void *menu, const char *title) {
    NSString *text = [NSString stringWithUTF8String:title];
    NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:text action:nil keyEquivalent:@""];
    NSMenu *submenu = [[NSMenu alloc] initWithTitle:text];
    submenu.autoenablesItems = NO;
    item.submenu = submenu;
    [(__bridge NSMenu *)menu addItem:item];
    return (__bridge void *)submenu;
}

// App Nap would slow the connection of an application without a window.
void heya_background_activity(int active) {
    static id<NSObject> activity;
    if (active && !activity) {
        activity = [NSProcessInfo.processInfo
            beginActivityWithOptions:NSActivityUserInitiatedAllowingIdleSystemSleep
                              reason:@"Receiving messages"];
    } else if (!active && activity) {
        [NSProcessInfo.processInfo endActivity:activity];
        activity = nil;
    }
}

// Hiding a full-screen window leaves its empty space behind, so leave full
// screen first. Returns 0 if the window is not full screen; otherwise `left`
// runs once it no longer is.
int heya_window_leave_full_screen(void *view, void (*left)(void)) {
    NSCAssert(NSThread.isMainThread, @"AppKit requires the main thread");
    NSWindow *window = [(__bridge NSView *)view window];
    if (!(window.styleMask & NSWindowStyleMaskFullScreen)) return 0;
    // The main and the call window can both be leaving.
    static NSHashTable *leaving;
    if (!leaving) leaving = [NSHashTable weakObjectsHashTable];
    if ([leaving containsObject:window]) return 1;
    [leaving addObject:window];
    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    __block __weak id observer;
    __weak NSWindow *closing = window;
    observer = [center addObserverForName:NSWindowDidExitFullScreenNotification
                                   object:window
                                    queue:nil
                               usingBlock:^(NSNotification *notification) {
        (void)notification;
        [NSNotificationCenter.defaultCenter removeObserver:observer];
        [leaving removeObject:closing];
        left();
    }];
    [window toggleFullScreen:nil];
    return 1;
}

// Calls `launched` if macOS starts Heya as a login item. The event that says so
// exists only once launching finishes, when winit creates the window; observers
// run in the order they were added, so call this before winit adds its own.
void heya_login_launch_watch(void (*launched)(void)) {
    static id observer;
    observer = [NSNotificationCenter.defaultCenter
        addObserverForName:NSApplicationDidFinishLaunchingNotification
                    object:nil
                     queue:nil
                usingBlock:^(NSNotification *notification) {
        (void)notification;
        [NSNotificationCenter.defaultCenter removeObserver:observer];
        observer = nil;
        NSAppleEventDescriptor *event =
            NSAppleEventManager.sharedAppleEventManager.currentAppleEvent;
        if (event.eventID == kAEOpenApplication &&
            [event paramDescriptorForKeyword:keyAEPropData].enumCodeValue ==
                keyAELaunchedAsLogInItem) launched();
    }];
}

// Adds this bundle to the user's Login Items or removes it. Returns whether
// macOS will do as asked; it will not after the user turned the item off in
// System Settings.
int heya_login_item(int wanted) {
    @autoreleasepool {
        if (@available(macOS 13.0, *)) {
            // A bare executable has no bundle that macOS could open.
            if (!NSBundle.mainBundle.bundleIdentifier) return !wanted;
            SMAppService *service = SMAppService.mainAppService;
            SMAppServiceStatus before = service.status;
            if (wanted) {
                if (before != SMAppServiceStatusEnabled &&
                    before != SMAppServiceStatusRequiresApproval) [service registerAndReturnError:nil];
                return service.status == SMAppServiceStatusEnabled;
            }
            if (before == SMAppServiceStatusNotRegistered ||
                before == SMAppServiceStatusNotFound) return 1;
            return [service unregisterAndReturnError:nil];
        }
        return !wanted;
    }
}
