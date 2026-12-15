// Heya's notifications through Apple's UserNotifications framework. Only an
// app bundle may use it; elsewhere, such as in tests, nothing is shown.
#import <Foundation/Foundation.h>
#import <UserNotifications/UserNotifications.h>
#include <stdbool.h>
#include <stdint.h>

typedef void (*HeyaNotificationClicked)(int64_t);
typedef void (*HeyaNotificationAnswered)(bool granted, int64_t error);

@interface HeyaNotificationDelegate : NSObject <UNUserNotificationCenterDelegate>
@property (nonatomic, assign) HeyaNotificationClicked clicked;
@end

// The notification center keeps only a weak reference.
static HeyaNotificationDelegate *delegate;

// Without a bundle identifier the notification center raises an exception.
static bool available(void) {
    NSBundle *bundle = NSBundle.mainBundle;
    return bundle.bundleIdentifier != nil && [bundle.bundlePath hasSuffix:@".app"];
}

@implementation HeyaNotificationDelegate
// While Heya is in front it still shows news from other chats. Quiet
// updates go only to the notification list.
- (void)userNotificationCenter:(UNUserNotificationCenter *)center
       willPresentNotification:(UNNotification *)notification
         withCompletionHandler:(void (^)(UNNotificationPresentationOptions))handler {
    NSNumber *popup = notification.request.content.userInfo[@"popup"];
    if (popup.boolValue) {
        handler(UNNotificationPresentationOptionBanner | UNNotificationPresentationOptionList |
                UNNotificationPresentationOptionSound);
    } else {
        handler(UNNotificationPresentationOptionList);
    }
}

// A click on the notification itself names its chat, or 0 for the summary.
- (void)userNotificationCenter:(UNUserNotificationCenter *)center
    didReceiveNotificationResponse:(UNNotificationResponse *)response
             withCompletionHandler:(void (^)(void))handler {
    if ([response.actionIdentifier isEqualToString:UNNotificationDefaultActionIdentifier]) {
        NSNumber *chat = response.notification.request.content.userInfo[@"chat"];
        int64_t value = chat ? chat.longLongValue : 0;
        HeyaNotificationClicked clicked = self.clicked;
        dispatch_async(dispatch_get_main_queue(), ^{
            clicked(value);
        });
    }
    handler();
}
@end

// Call before the application finishes launching, so that the click that
// launched Heya arrives too.
bool heya_notifications_watch(HeyaNotificationClicked clicked) {
    if (!available()) return false;
    delegate = [HeyaNotificationDelegate new];
    delegate.clicked = clicked;
    UNUserNotificationCenter.currentNotificationCenter.delegate = delegate;
    return true;
}

// macOS asks the user once and remembers the answer; System Settings →
// Notifications changes it. `answered` runs on any thread; the error is 0 or
// Apple's UNErrorCode, such as 1 if Heya is not allowed to notify.
void heya_notifications_authorize(HeyaNotificationAnswered answered) {
    if (!available()) return;
    [UNUserNotificationCenter.currentNotificationCenter
        requestAuthorizationWithOptions:(UNAuthorizationOptionAlert | UNAuthorizationOptionSound)
                      completionHandler:^(BOOL granted, NSError *error) {
                          answered(granted, error.code);
                      }];
}

// Adds a notification, replacing the one with the same identifier. From
// macOS 12 a quiet one is passive: it goes to the notification list without
// a banner or sound.
bool heya_notification_show(const char *identifier, const char *title, const char *body,
                            int64_t chat, bool popup) {
    if (!available()) return false;
    @autoreleasepool {
        NSString *name = [NSString stringWithUTF8String:identifier];
        UNMutableNotificationContent *content = [UNMutableNotificationContent new];
        content.title = [NSString stringWithUTF8String:title] ?: @"Heya";
        content.body = [NSString stringWithUTF8String:body] ?: @"";
        content.threadIdentifier = name;
        content.userInfo = @{@"chat" : @(chat), @"popup" : @(popup)};
        if (popup) content.sound = UNNotificationSound.defaultSound;
        if (@available(macOS 12.0, *)) {
            content.interruptionLevel =
                popup ? UNNotificationInterruptionLevelActive : UNNotificationInterruptionLevelPassive;
        }
        UNNotificationRequest *request = [UNNotificationRequest requestWithIdentifier:name
                                                                              content:content
                                                                              trigger:nil];
        [UNUserNotificationCenter.currentNotificationCenter addNotificationRequest:request
                                                             withCompletionHandler:nil];
    }
    return true;
}
