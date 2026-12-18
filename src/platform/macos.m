// Apple platform services. AppKit entry points run only on the main thread;
// Quartz PDF rendering runs in a disposable helper process, without account data.
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreServices/CoreServices.h>
#import <CoreText/CoreText.h>
#import <ImageIO/ImageIO.h>
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#import <Security/Security.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include <stdio.h>
#include <libproc.h>
#include <sandbox.h>
#include <sys/resource.h>
#include <sys/sysctl.h>

typedef void (*HeyaOpenURL)(const char *);
// Identifies a call's own window and names its saved frame.
static NSString *const callWindow = @"HeyaCallWindow";

@interface HeyaURLDelegate : NSObject <NSApplicationDelegate>
@property (nonatomic, assign) HeyaOpenURL openURL;
@property (nonatomic, assign) void (*reopen)(void);
@property (nonatomic, assign) void (*quit)(void);
@end

@implementation HeyaURLDelegate
- (void)application:(NSApplication *)application openURLs:(NSArray<NSURL *> *)urls {
    (void)application;
    for (NSURL *url in urls) {
        const char *value = url.absoluteString.UTF8String;
        // The Rust callback copies the string before returning.
        if (value) self.openURL(value);
    }
}
- (BOOL)applicationShouldHandleReopen:(NSApplication *)application hasVisibleWindows:(BOOL)visible {
    if (!self.reopen) return YES;
    if (visible) {
        // A call's own window does not stand in for a closed main window.
        BOOL call = NO;
        for (NSWindow *window in application.windows) {
            if ([window.identifier isEqualToString:callWindow]) call |= window.visible;
            else if (window.canBecomeMainWindow && (window.visible || window.miniaturized)) return YES;
        }
        if (!call) return YES;
    }
    self.reopen();
    return NO;
}
// AppKit's own termination ends the process without Heya's shutdown. Leave the
// event loop instead, except when logging out: refusing would cancel that.
- (NSApplicationTerminateReply)applicationShouldTerminate:(NSApplication *)application {
    (void)application;
    NSAppleEventDescriptor *event =
        NSAppleEventManager.sharedAppleEventManager.currentAppleEvent;
    if (!self.quit || [event attributeDescriptorForKeyword:kAEQuitReason]) return NSTerminateNow;
    self.quit();
    return NSTerminateCancel;
}
@end

static HeyaURLDelegate *delegate;

int heya_whatsapp_links_install(HeyaOpenURL openURL) {
    NSCAssert([NSThread isMainThread], @"AppKit requires the main thread");
    @autoreleasepool {
        // Winit 0.31 uses lifecycle notifications and leaves the delegate available.
        // Keep our delegate alive and leave any existing delegate in place.
        if (!NSApp || NSApp.delegate) return 0;
        delegate = [HeyaURLDelegate new];
        delegate.openURL = openURL;
        NSApp.delegate = delegate;
        return 1;
    }
}

// After heya_whatsapp_links_install, on the main thread.
void heya_application_events(void (*reopen)(void), void (*quit)(void)) {
    delegate.reopen = reopen;
    delegate.quit = quit;
}

typedef void (*HeyaDefaultURLResult)(void *, int);

void heya_whatsapp_links_set_default(void *context, HeyaDefaultURLResult reply) {
    NSCAssert([NSThread isMainThread], @"AppKit requires the main thread");
    @autoreleasepool {
        if (@available(macOS 12.0, *)) {
            NSBundle *bundle = NSBundle.mainBundle;
            if ([bundle objectForInfoDictionaryKey:@"CFBundleURLTypes"]) {
                [NSWorkspace.sharedWorkspace setDefaultApplicationAtURL:bundle.bundleURL
                    toOpenURLsWithScheme:@"whatsapp" completionHandler:^(NSError *error) {
                        reply(context, error == nil);
                    }];
                return;
            }
        }
        reply(context, 0);
    }
}

void heya_dock_badge(uint32_t count) {
    NSCAssert([NSThread isMainThread], @"AppKit requires the main thread");
    @autoreleasepool {
        NSApp.dockTile.badgeLabel = count ? [NSString stringWithFormat:@"%u", count] : nil;
    }
}

void heya_startup_system_info(char *output, size_t capacity) {
    @autoreleasepool {
        NSOperatingSystemVersion os = NSProcessInfo.processInfo.operatingSystemVersion;
        char model[128] = "unknown", cpu[128] = "unknown";
        size_t modelSize = sizeof(model), cpuSize = sizeof(cpu);
        sysctlbyname("hw.model", model, &modelSize, NULL, 0);
        sysctlbyname("machdep.cpu.brand_string", cpu, &cpuSize, NULL, 0);
        model[sizeof(model) - 1] = 0;
        cpu[sizeof(cpu) - 1] = 0;
        snprintf(output, capacity, "macos=%ld.%ld.%ld model=%s cpu=%s main_thread=%s",
                 (long)os.majorVersion, (long)os.minorVersion, (long)os.patchVersion,
                 model, cpu, NSThread.isMainThread ? "yes" : "no");
    }
}

static CAMetalLayer *metalLayer(CALayer *layer) {
    if ([layer isKindOfClass:CAMetalLayer.class]) return (CAMetalLayer *)layer;
    for (CALayer *child in layer.sublayers) {
        CAMetalLayer *found = metalLayer(child);
        if (found) return found;
    }
    return nil;
}

// What could hide the window from its user, as the window server sees it: the
// windows in front of it, its own alpha there, a sleeping display, a locked
// session. Counts and areas only, never another application's name or title.
static void windowSurroundings(NSWindow *window, char *output, size_t capacity) {
    CGWindowID number = (CGWindowID)window.windowNumber;
    CGRect frame = CGRectNull;
    int onscreen = -1;
    double alpha = -1;
    NSArray *own = CFBridgingRelease(CGWindowListCopyWindowInfo(
        kCGWindowListOptionIncludingWindow, number));
    NSDictionary *info = own.firstObject;
    if (info) {
        CGRectMakeWithDictionaryRepresentation(
            (__bridge CFDictionaryRef)info[(__bridge id)kCGWindowBounds], &frame);
        onscreen = [info[(__bridge id)kCGWindowIsOnscreen] intValue];
        alpha = [info[(__bridge id)kCGWindowAlpha] doubleValue];
    }
    int above = 0;
    double covered = 0;
    NSArray *front = CFBridgingRelease(CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenAboveWindow, number));
    for (NSDictionary *over in front) {
        CGRect other;
        if ([over[(__bridge id)kCGWindowAlpha] doubleValue] <= 0 ||
            !CGRectMakeWithDictionaryRepresentation(
                (__bridge CFDictionaryRef)over[(__bridge id)kCGWindowBounds], &other))
            continue;
        CGRect shared = CGRectIntersection(frame, other);
        if (CGRectIsEmpty(shared)) continue;
        above++;
        covered = fmax(covered, shared.size.width * shared.size.height /
                                    (frame.size.width * frame.size.height));
    }
    NSNumber *screen = window.screen.deviceDescription[@"NSScreenNumber"];
    NSDictionary *session = CFBridgingRelease(CGSessionCopyCurrentDictionary());
    snprintf(output, capacity,
             "server_onscreen=%d server_alpha=%.2f windows_over=%d largest_cover=%.0f%% "
             "display_asleep=%d session_locked=%d session_on_console=%d",
             onscreen, alpha, above, covered * 100,
             screen ? CGDisplayIsAsleep(screen.unsignedIntValue) != 0 : -1,
             [session[@"CGSSessionScreenIsLocked"] intValue],
             [session[(__bridge id)kCGSessionOnConsoleKey] intValue]);
}

// What draws the window and whether it can be seen. Slint's GPU renderer draws
// into a CAMetalLayer, its CPU renderer into a plain one. Slint keeps a window at
// alpha 0 if the GPU frame it draws before showing it fails, until one succeeds
// (see patches/wgpu-hal-first-frame.patch). Excludes titles and other applications. `surroundings` also
// asks the window server, which is too slow for every sample.
void heya_window_report(void *view, bool surroundings, char *output, size_t capacity) {
    NSCAssert(NSThread.isMainThread, @"AppKit requires the main thread");
    @autoreleasepool {
        NSView *content = (__bridge NSView *)view;
        NSWindow *window = content.window;
        CAMetalLayer *metal = metalLayer(content.layer);
        NSSize screen = window.screen.frame.size;
        snprintf(output, capacity,
                 "renderer=%s gpu=\"%s\" drawable=%.0fx%.0f alpha=%.2f occlusion_visible=%d "
                 "visible=%d minimized=%d active_space=%d app_active=%d app_hidden=%d "
                 "screen=%.0fx%.0f screen_scale=%.1f",
                 metal ? "gpu-metal" : "cpu", metal.device.name.UTF8String ?: "none",
                 metal.drawableSize.width, metal.drawableSize.height, window.alphaValue,
                 (window.occlusionState & NSWindowOcclusionStateVisible) != 0, window.visible,
                 window.miniaturized, window.onActiveSpace, NSApp.active, NSApp.hidden,
                 screen.width, screen.height, window.screen.backingScaleFactor);
        size_t used = strnlen(output, capacity);
        if (surroundings && used + 1 < capacity) {
            output[used++] = ' ';
            windowSurroundings(window, output + used, capacity - used);
        }
    }
}

typedef void (*HeyaPanelReply)(uint64_t, const char *const *, size_t);
static NSMutableDictionary<NSNumber *, NSSavePanel *> *panels;

// Called once on a background worker. Probe native shaping, including joined
// sequences, rather than guessing emoji support from the macOS version.
void heya_emoji_support(const char *catalogue, uint8_t *supported, size_t count) {
    @autoreleasepool {
        memset(supported, 0, count);
        NSArray<NSString *> *values = [[NSString stringWithUTF8String:catalogue] componentsSeparatedByString:@"\n"];
        if (values.count != count) return;
        CTFontRef font = CTFontCreateWithName(CFSTR("Apple Color Emoji"), 24, NULL);
        NSDictionary *attributes = @{(__bridge NSString *)kCTFontAttributeName: (__bridge id)font};
        NSAttributedString *reference = [[NSAttributedString alloc] initWithString:@"😀" attributes:attributes];
        CTLineRef referenceLine = CTLineCreateWithAttributedString((__bridge CFAttributedStringRef)reference);
        double cellWidth = CTLineGetTypographicBounds(referenceLine, NULL, NULL, NULL);
        CFRelease(referenceLine);
        for (NSUInteger i = 0; i < count; ++i) {
            NSAttributedString *text = [[NSAttributedString alloc] initWithString:values[i] attributes:attributes];
            CTLineRef line = CTLineCreateWithAttributedString((__bridge CFAttributedStringRef)text);
            // A joined emoji can contain multiple overlapping glyphs. Reject
            // unjoined sequences spanning multiple emoji cells, not glyph count.
            BOOL available = CTLineGetTypographicBounds(line, NULL, NULL, NULL) <= cellWidth * 1.5;
            CFArrayRef runs = CTLineGetGlyphRuns(line);
            for (CFIndex j = 0; available && j < CFArrayGetCount(runs); ++j) {
                CTRunRef run = CFArrayGetValueAtIndex(runs, j);
                CTFontRef used = CFDictionaryGetValue(CTRunGetAttributes(run), kCTFontAttributeName);
                CFStringRef name = CTFontCopyPostScriptName(used);
                available = !CFStringHasPrefix(name, CFSTR("LastResort"));
                CFRelease(name);
            }
            supported[i] = available;
            CFRelease(line);
        }
        CFRelease(font);
    }
}

static NSURL *fileURL(const char *path) {
    if (!path || !*path) return nil;
    return [NSURL fileURLWithFileSystemRepresentation:path isDirectory:YES relativeToURL:nil];
}

// kind: 0 save, 1 documents, 2 JPEG/PNG photos, 3 folder.
void heya_panel_begin(uint64_t identifier, uint32_t kind, const char *name,
                      const char *folder, HeyaPanelReply reply) {
    NSCAssert([NSThread isMainThread], @"AppKit requires the main thread");
    @autoreleasepool {
        if (!panels) panels = [NSMutableDictionary new];
        NSSavePanel *panel;
        if (kind == 0) {
            panel = [NSSavePanel savePanel];
            panel.title = @"Save";
            panel.nameFieldStringValue = [NSString stringWithUTF8String:name] ?: @"Attachment";
        } else {
            NSOpenPanel *open = [NSOpenPanel openPanel];
            open.canChooseDirectories = kind == 3;
            open.canChooseFiles = kind != 3;
            open.allowsMultipleSelection = kind != 3;
            open.title = kind == 3 ? @"Choose download folder" :
                         kind == 2 ? @"Choose photos and videos" : @"Choose files";
            if (kind == 2) {
                // The photo formats Heya decodes, and videos. Those it cannot
                // send as a playable video are sent as files.
                open.allowedContentTypes =
                    @[UTTypeJPEG, UTTypePNG, UTTypeMPEG4Movie, UTTypeQuickTimeMovie,
                      [UTType typeWithFilenameExtension:@"m4v"]];
                open.allowsOtherFileTypes = NO;
            }
            panel = open;
        }
        panel.canCreateDirectories = YES;
        panel.directoryURL = fileURL(folder);
        panels[@(identifier)] = panel;
        void (^completion)(NSModalResponse) = ^(NSModalResponse response) {
            NSArray<NSURL *> *urls = @[];
            if (response == NSModalResponseOK) {
                urls = kind == 0 ? (panel.URL ? @[panel.URL] : @[]) : ((NSOpenPanel *)panel).URLs;
            }
            if (urls.count > 100) {
                reply(identifier, NULL, SIZE_MAX);
            } else {
                const char *paths[100];
                for (NSUInteger i = 0; i < urls.count; ++i) {
                    paths[i] = urls[i].fileSystemRepresentation;
                }
                // URL storage stays alive through this synchronous callback.
                reply(identifier, paths, urls.count);
            }
            [panels removeObjectForKey:@(identifier)];
        };
        NSWindow *parent = NSApp.mainWindow;
        // A sheet would be lost on a window that Slint still keeps transparent.
        if (parent.visible && parent.alphaValue > 0 && ![parent isKindOfClass:[NSPanel class]]) {
            [panel beginSheetModalForWindow:parent completionHandler:completion];
        } else {
            // The menu bar icon does not make Heya the active application.
            [NSApp activateIgnoringOtherApps:YES];
            [panel beginWithCompletionHandler:completion];
        }
    }
}

// Any thread. Leaves `output` empty when the file no longer exists.
void heya_file_reference_path(const char *reference, char *output, size_t capacity) {
    output[0] = 0;
    @autoreleasepool {
        NSString *path = [NSString stringWithUTF8String:reference];
        NSURL *url = path ? [NSURL URLWithString:[@"file://" stringByAppendingString:path]] : nil;
        NSURL *file = url.isFileReferenceURL ? url.filePathURL : nil;
        if (file && ![file getFileSystemRepresentation:output maxLength:capacity]) output[0] = 0;
    }
}

void heya_panel_cancel(uint64_t identifier) {
    NSCAssert([NSThread isMainThread], @"AppKit requires the main thread");
    [panels[@(identifier)] cancel:nil];
}

// Everything not listed is denied: user files, Heya's data and executable, all
// writes, the network, other processes, Mach and XPC services, IOKit devices and
// mapping new code. Quartz reads system fonts, color profiles and framework
// resources directly; font and image services are not needed.
static const char pdfProfile[] =
    "(version 1)\n"
    "(deny default)\n"
    "(allow file-read* (subpath \"/System/Library\"))\n"
    "(allow sysctl-read (sysctl-name-prefix \"hw.\")"
    " (sysctl-name \"kern.osproductversion\"))\n";

// Confine this process for good, before it reads a PDF. Returns 0 on failure,
// when the caller must not continue.
int heya_pdf_confine(void) {
    @autoreleasepool {
        // ImageIO reads the main bundle's dictionary before decoding a JPEG and
        // crashes without one. CoreFoundation caches it; afterwards the
        // executable's own directory cannot be read.
        CFBundleRef bundle = CFBundleGetMainBundle();
        if (!bundle) return 0;
        CFBundleGetInfoDictionary(bundle);
        // The Linux and Windows CPU limit. macOS does not enforce RLIMIT_AS;
        // the parent watches memory instead (pdf_preview.rs).
        const struct rlimit cpu = {5, 5}, none = {0, 0};
        if (setrlimit(RLIMIT_CPU, &cpu) || setrlimit(RLIMIT_CORE, &none) ||
            setrlimit(RLIMIT_FSIZE, &none)) return 0;
        char *error = NULL;
        // Deprecated without a replacement for a helper that must be stricter
        // than App Sandbox, which applies to a whole signed executable.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        int failed = sandbox_init(pdfProfile, 0, &error);
        if (error) sandbox_free_error(error);
#pragma clang diagnostic pop
        return failed == 0;
    }
}

// The memory charged to a child process, or 0 once it has exited.
uint64_t heya_process_footprint(int pid) {
    struct rusage_info_v4 usage;
    if (proc_pid_rusage(pid, RUSAGE_INFO_V4, (rusage_info_t *)&usage)) return 0;
    return usage.ri_phys_footprint;
}

// The page count, or 0 when the document cannot be opened.
size_t heya_pdf_pages(const uint8_t *bytes, size_t length) {
    @autoreleasepool {
        CGDataProviderRef provider = CGDataProviderCreateWithData(NULL, bytes, length, NULL);
        if (!provider) return 0;
        CGPDFDocumentRef document = CGPDFDocumentCreateWithProvider(provider);
        CGDataProviderRelease(provider);
        if (!document) return 0;
        size_t pages = CGPDFDocumentGetNumberOfPages(document);
        CGPDFDocumentRelease(document);
        return pages;
    }
}

// Return a bounded, white-backed PNG of page `index` (1-based): a width x height
// strip from the top or, with height 0, the whole page with its longest edge at
// most width. Only `upscale` lets a small page grow to that edge (the viewer on
// HiDPI displays). CoreGraphics handles crop boxes and rotations; ImageIO
// encodes the result entirely in RAM. *pages receives the page count.
int heya_pdf_render(const uint8_t *bytes, size_t length, size_t index, uint32_t width,
                    uint32_t height, int upscale, size_t limit, uint8_t **output,
                    size_t *size, size_t *pages) {
    @autoreleasepool {
        CGDataProviderRef provider = CGDataProviderCreateWithData(NULL, bytes, length, NULL);
        if (!provider) return 0;
        CGPDFDocumentRef document = CGPDFDocumentCreateWithProvider(provider);
        CGDataProviderRelease(provider);
        if (!document) return 0;
        *pages = CGPDFDocumentGetNumberOfPages(document);
        if (index < 1 || index > *pages) { CGPDFDocumentRelease(document); return 0; }
        CGPDFPageRef page = CGPDFDocumentGetPage(document, index);
        if (!page) { CGPDFDocumentRelease(document); return 0; }
        CGRect crop = CGPDFPageGetBoxRect(page, kCGPDFCropBox);
        int rotation = CGPDFPageGetRotationAngle(page) % 180;
        CGFloat pageWidth = rotation ? crop.size.height : crop.size.width;
        CGFloat pageHeight = rotation ? crop.size.width : crop.size.height;
        if (!isfinite(pageWidth) || !isfinite(pageHeight) || pageWidth <= 0 || pageHeight <= 0) {
            CGPDFDocumentRelease(document); return 0;
        }
        CGFloat scaledWidth = width;
        CGFloat scaledHeight = ceil(pageHeight * width / pageWidth);
        if (height == 0) {
            // Without upscale the target never exceeds the page box, which
            // the drawing transform can map directly (it only scales down).
            CGFloat scale = width / fmax(pageWidth, pageHeight);
            if (!upscale) scale = fmin(1, scale);
            scaledWidth = fmax(1, round(pageWidth * scale));
            scaledHeight = fmax(1, round(pageHeight * scale));
            width = (uint32_t)scaledWidth;
            height = (uint32_t)scaledHeight;
        }
        if (!isfinite(scaledHeight) || scaledHeight > 1000000) {
            CGPDFDocumentRelease(document); return 0;
        }
        CGColorSpaceRef color = CGColorSpaceCreateDeviceRGB();
        CGContextRef context = CGBitmapContextCreate(NULL, width, height, 8, width * 4,
            color, kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
        CGColorSpaceRelease(color);
        if (!context) { CGPDFDocumentRelease(document); return 0; }
        CGContextSetRGBFillColor(context, 1, 1, 1, 1);
        CGContextFillRect(context, CGRectMake(0, 0, width, height));
        if (upscale) {
            // GetDrawingTransform never scales up. Map the box at its own size
            // (rotation and origin only), then scale the context to the target.
            CGContextScaleCTM(context, scaledWidth / pageWidth, scaledHeight / pageHeight);
            CGContextConcatCTM(context, CGPDFPageGetDrawingTransform(page, kCGPDFCropBox,
                CGRectMake(0, 0, pageWidth, pageHeight), 0, true));
        } else {
            CGContextTranslateCTM(context, 0, height - scaledHeight);
            CGContextConcatCTM(context, CGPDFPageGetDrawingTransform(page, kCGPDFCropBox,
                CGRectMake(0, 0, scaledWidth, scaledHeight), 0, true));
        }
        CGContextDrawPDFPage(context, page);
        CGPDFDocumentRelease(document);
        CGImageRef image = CGBitmapContextCreateImage(context);
        CGContextRelease(context);
        if (!image) return 0;
        CFMutableDataRef data = CFDataCreateMutable(NULL, 0);
        CGImageDestinationRef destination = CGImageDestinationCreateWithData(data,
            CFSTR("public.png"), 1, NULL);
        bool ok = false;
        if (destination) {
            CGImageDestinationAddImage(destination, image, NULL);
            ok = CGImageDestinationFinalize(destination);
            CFRelease(destination);
        }
        CGImageRelease(image);
        CFIndex count = CFDataGetLength(data);
        if (ok && count > 0 && (size_t)count <= limit) {
            *output = malloc((size_t)count);
            ok = *output != NULL;
            if (ok) {
                memcpy(*output, CFDataGetBytePtr(data), (size_t)count);
                *size = (size_t)count;
            }
        } else { ok = false; }
        CFRelease(data);
        return ok ? 1 : 0;
    }
}

void heya_native_free(void *bytes) { free(bytes); }

// AppKit stores and adjusts the frame (including display topology) in native
// user defaults. Save only the normal frame so Zoom/Full Screen cannot replace it.
uint32_t heya_window_restore(void *view, double *size) {
    NSCAssert(NSThread.isMainThread, @"AppKit requires the main thread");
    NSWindow *window = [(__bridge NSView *)view window];
    if (!window) return 0;
    [window.windowController setShouldCascadeWindows:NO];
    [window setFrameUsingName:@"HeyaMainWindow"];
    NSSize content = [window contentRectForFrameRect:window.frame].size;
    size[0] = content.width; size[1] = content.height;
    return (uint32_t)[NSUserDefaults.standardUserDefaults integerForKey:@"HeyaMainWindowMode"] & 3;
}
void heya_window_save(void *view, uint32_t normal, uint32_t flags) {
    NSCAssert(NSThread.isMainThread, @"AppKit requires the main thread");
    NSWindow *window = [(__bridge NSView *)view window];
    if (!window || window.miniaturized) return;
    if (normal && !window.zoomed && !(window.styleMask & NSWindowStyleMaskFullScreen))
        [window saveFrameUsingName:@"HeyaMainWindow"];
    NSUserDefaults *defaults = NSUserDefaults.standardUserDefaults;
    if ([defaults integerForKey:@"HeyaMainWindowMode"] != flags)
        [defaults setInteger:flags forKey:@"HeyaMainWindowMode"];
}

// Finding an item without its password needs no permission; deleting it needs
// none either. Reading the password would ask for the user's.
int32_t heya_keychain_delete(const char *service, const char *account) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    SecKeychainItemRef item = NULL;
    OSStatus status = SecKeychainFindGenericPassword(NULL, (UInt32)strlen(service), service,
        (UInt32)strlen(account), account, NULL, NULL, &item);
    if (status == errSecSuccess) {
        status = SecKeychainItemDelete(item);
        CFRelease(item);
    }
#pragma clang diagnostic pop
    return status;
}

void heya_defaults_forget(void) {
    @autoreleasepool {
        // A program outside an app bundle has its defaults under its own name.
        NSString *domain = NSBundle.mainBundle.bundleIdentifier ?: NSProcessInfo.processInfo.processName;
        [NSUserDefaults.standardUserDefaults removePersistentDomainForName:domain];
    }
}

// A call's window keeps its own frame, apart from the main window's. Returns 1
// with the restored content size, or 0 if it had none.
int heya_call_window_prepare(void *view, double *size) {
    NSCAssert(NSThread.isMainThread, @"AppKit requires the main thread");
    NSWindow *window = [(__bridge NSView *)view window];
    if (!window) return 0;
    window.identifier = callWindow;
    window.appearance = [NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
    if (![window setFrameUsingName:callWindow]) {
        [window center];
        return 0;
    }
    NSSize content = [window contentRectForFrameRect:window.frame].size;
    size[0] = content.width; size[1] = content.height;
    return 1;
}
void heya_call_window_save(void *view) {
    NSCAssert(NSThread.isMainThread, @"AppKit requires the main thread");
    NSWindow *window = [(__bridge NSView *)view window];
    if (window && !window.miniaturized && !window.zoomed &&
        !(window.styleMask & NSWindowStyleMaskFullScreen))
        [window saveFrameUsingName:callWindow];
}
void heya_call_window_raise(void *view) {
    NSCAssert(NSThread.isMainThread, @"AppKit requires the main thread");
    NSWindow *window = [(__bridge NSView *)view window];
    if (window.miniaturized) [window deminiaturize:nil];
    [window makeKeyAndOrderFront:nil];
}
