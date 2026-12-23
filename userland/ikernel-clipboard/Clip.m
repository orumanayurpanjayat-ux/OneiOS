// SPDX-License-Identifier: GPL-3.0-or-later
// iDroid's clipboard service now shares an app with its installer. Keep the
// standalone foreground Clip.app contract used by OneiOS.
#import <UIKit/UIKit.h>

extern void startClipboard(UILabel *statusLabel);

@interface ClipDelegate : UIResponder <UIApplicationDelegate>
@property(nonatomic, strong) UIWindow *window;
@end

@implementation ClipDelegate
- (BOOL)application:(UIApplication *)application didFinishLaunchingWithOptions:(NSDictionary *)options {
    self.window = [[UIWindow alloc] initWithFrame:UIScreen.mainScreen.bounds];
    UIViewController *controller = [UIViewController new];
    UILabel *status = [[UILabel alloc] initWithFrame:self.window.bounds];
    status.backgroundColor = UIColor.systemBackgroundColor;
    status.textAlignment = NSTextAlignmentCenter;
    status.font = [UIFont preferredFontForTextStyle:UIFontTextStyleTitle1];
    status.text = @"iDroid Clip";
    controller.view = status;
    self.window.rootViewController = controller;
    [self.window makeKeyAndVisible];
    startClipboard(status);
    return YES;
}
@end

int main(int argc, char **argv) {
    @autoreleasepool {
        return UIApplicationMain(argc, argv, nil, NSStringFromClass(ClipDelegate.class));
    }
}
