#import <AppKit/AppKit.h>
#import <WebKit/WebKit.h>

typedef struct {
    uint32_t window, fill, border, text, muted, accent;
} KilnBrowserTheme;

typedef void (^KilnReply)(NSDictionary *);

static NSColor *color(uint32_t rgba) {
    return [NSColor colorWithSRGBRed:((rgba >> 24) & 0xff) / 255.0 green:((rgba >> 16) & 0xff) / 255.0
                                blue:((rgba >> 8) & 0xff) / 255.0 alpha:(rgba & 0xff) / 255.0];
}

static BOOL browserURL(NSURL *url) {
    NSString *scheme = url.scheme.lowercaseString;
    return url.host.length && ([scheme isEqualToString:@"http"] || [scheme isEqualToString:@"https"]);
}

static NSURL *typedURL(NSString *text) {
    NSString *value = [text stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet];
    if (!value.length) return nil;
    if (![value containsString:@"://"]) {
        // Bare ports and hosts default to plain HTTP, which is what local dev servers speak.
        if ([value rangeOfString:@"^[0-9]+$" options:NSRegularExpressionSearch].location != NSNotFound)
            value = [@"localhost:" stringByAppendingString:value];
        value = [@"http://" stringByAppendingString:value];
    }
    NSURL *url = [NSURL URLWithString:value];
    return browserURL(url) ? url : nil;
}

static const NSInteger PRESETS = 4;
static NSString *const PRESET_NAMES[] = {@"Fill panel", @"Phone · 390 × 844", @"Tablet · 768 × 1024", @"Desktop · 1280 × 800"};
static const NSSize PRESET_SIZES[] = {{0, 0}, {390, 844}, {768, 1024}, {1280, 800}};
static const NSUInteger CONSOLE_LIMIT = 50;

// Runs in an isolated content world: the page cannot see or replace these helpers,
// while the DOM, and events dispatched on it, are shared with the page.
static NSString *const AUTOMATION = @R"JS(
globalThis.kiln = (() => {
  let refs = new Map(), next = 1;
  const visible = el => {
    const style = getComputedStyle(el), box = el.getBoundingClientRect();
    return style.visibility !== 'hidden' && style.display !== 'none' && box.width > 0 && box.height > 0;
  };
  const clean = s => (s || '').replace(/\s+/g, ' ').trim();
  const clip = (s, n) => s.length > n ? s.slice(0, n) + '…' : s;
  const role = el => {
    const explicit = el.getAttribute('role');
    if (explicit) return explicit;
    const tag = el.tagName.toLowerCase(), type = (el.getAttribute('type') || '').toLowerCase();
    if (tag === 'a' && el.hasAttribute('href')) return 'link';
    if (tag === 'button' || tag === 'summary') return 'button';
    if (tag === 'select') return el.multiple ? 'listbox' : 'combobox';
    if (tag === 'textarea') return 'textbox';
    if (tag === 'input') {
      if (type === 'hidden') return null;
      return {checkbox: 'checkbox', radio: 'radio', range: 'slider', button: 'button', submit: 'button',
              reset: 'button', image: 'button', search: 'searchbox', file: 'button'}[type] || 'textbox';
    }
    if (/^h[1-6]$/.test(tag)) return 'heading';
    if (tag === 'img') return el.getAttribute('alt') ? 'img' : null;
    if (el.isContentEditable && el.parentElement && !el.parentElement.isContentEditable) return 'textbox';
    return null;
  };
  const name = el => {
    const label = el.getAttribute('aria-label');
    if (label) return clean(label);
    const by = el.getAttribute('aria-labelledby');
    if (by) return clean(by.split(/\s+/).map(id => document.getElementById(id)?.innerText || '').join(' '));
    if (el.labels && el.labels.length) return clean(el.labels[0].innerText);
    if (el.tagName === 'IMG') return clean(el.getAttribute('alt'));
    if (el.tagName === 'INPUT' && ['submit', 'button', 'reset'].includes(el.type)) return clean(el.value);
    if (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') return clean(el.getAttribute('placeholder') || el.getAttribute('title'));
    return clip(clean(el.innerText || el.textContent), 120);
  };
  const interactive = r => ['link', 'button', 'textbox', 'searchbox', 'checkbox', 'radio', 'combobox', 'listbox',
    'slider', 'switch', 'tab', 'menuitem', 'option', 'spinbutton'].includes(r);
  function snapshot(limit) {
    refs = new Map();
    const lines = [];
    let size = 0, truncated = false;
    const emit = (depth, text) => {
      if (truncated) return;
      const line = '  '.repeat(depth) + '- ' + text;
      size += line.length + 1;
      if (size > limit) { truncated = true; return; }
      lines.push(line);
    };
    const walk = (node, depth) => {
      if (truncated) return;
      if (node.nodeType === Node.TEXT_NODE) {
        const text = clean(node.textContent);
        if (text) emit(depth, 'text: ' + JSON.stringify(clip(text, 200)));
        return;
      }
      if (node.nodeType !== Node.ELEMENT_NODE) return;
      const el = node, tag = el.tagName;
      if (['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'SVG', 'HEAD'].includes(tag.toUpperCase())) return;
      if (el.getAttribute('aria-hidden') === 'true' || !visible(el) && !el.querySelector('*')) return;
      if (!visible(el) && getComputedStyle(el).display === 'none') return;
      const r = role(el);
      if (r) {
        const ref = 'e' + next++;
        refs.set(ref, new WeakRef(el));
        let text = r;
        const n = name(el);
        if (n) text += ' ' + JSON.stringify(n);
        if (r === 'heading') text += ' [level=' + (el.getAttribute('aria-level') || (/^H[1-6]$/.test(tag) ? tag[1] : 2)) + ']';
        if (el.disabled) text += ' [disabled]';
        if (el.checked) text += ' [checked]';
        if (document.activeElement === el) text += ' [focused]';
        if (interactive(r) || el.tabIndex >= 0) text += ' [ref=' + ref + ']';
        if (r === 'link') text += ' → ' + el.getAttribute('href');
        if ((r === 'textbox' || r === 'searchbox' || r === 'combobox') && 'value' in el && el.value)
          text += ': ' + JSON.stringify(clip(String(el.type === 'password' ? '••••' : el.value), 200));
        emit(depth, text);
        // Leaf controls already carry their text as the name.
        if (['link', 'button', 'textbox', 'searchbox', 'combobox', 'heading', 'img', 'option'].includes(r)) return;
        depth++;
      }
      for (const child of el.shadowRoot ? el.shadowRoot.childNodes : el.childNodes) walk(child, depth);
    };
    walk(document.body || document.documentElement, 0);
    if (truncated) lines.push('- … (truncated; scroll, or narrow with evaluate)');
    return lines.join('\n');
  }
  function target(ref) {
    const el = refs.get(ref)?.deref();
    if (!el || !el.isConnected) throw new Error('Unknown or stale ref ' + ref + '. Take a new snapshot.');
    return el;
  }
  function pointer(el, types) {
    el.scrollIntoView({block: 'center', inline: 'center'});
    const box = el.getBoundingClientRect(), x = box.left + box.width / 2, y = box.top + box.height / 2;
    const top = document.elementFromPoint(x, y);
    for (const type of types) {
      const Event = type.startsWith('pointer') ? PointerEvent : MouseEvent;
      el.dispatchEvent(new Event(type, {bubbles: true, cancelable: true, composed: true, view: window,
        clientX: x, clientY: y, button: 0, buttons: type.endsWith('down') ? 1 : 0, pointerType: 'mouse'}));
    }
    return top && top !== el && !el.contains(top) ? 'Note: the element was covered by <' + top.tagName.toLowerCase() + '>.' : '';
  }
  function setValue(el, value) {
    const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, value);
  }
  function act(a) {
    if (a.kind === 'scroll' && !a.ref) { window.scrollBy(a.deltaX || 0, a.deltaY || 0); return 'Scrolled the page.'; }
    if (a.kind === 'press' && !a.ref) return press(document.activeElement || document.body, a.key);
    const el = target(a.ref);
    switch (a.kind) {
      case 'click': {
        const note = pointer(el, ['pointerover', 'mouseover', 'pointerdown', 'mousedown']);
        if (el.focus) el.focus();
        pointer(el, ['pointerup', 'mouseup']);
        el.click();
        return clean('Clicked ' + a.ref + '. ' + note);
      }
      case 'hover':
        return clean('Hovered ' + a.ref + '. ' + pointer(el, ['pointerover', 'pointerenter', 'mouseover', 'mouseenter', 'pointermove', 'mousemove']));
      case 'type': {
        el.scrollIntoView({block: 'center'});
        el.focus();
        const text = String(a.text ?? '');
        if (el.isContentEditable) {
          if (a.clear) document.execCommand('selectAll');
          document.execCommand('insertText', false, text);
        } else if ('value' in el) {
          setValue(el, (a.clear ? '' : el.value) + text);
          el.dispatchEvent(new InputEvent('input', {bubbles: true, composed: true, inputType: 'insertText', data: text}));
          el.dispatchEvent(new Event('change', {bubbles: true}));
        } else throw new Error(a.ref + ' does not accept text.');
        return 'Typed into ' + a.ref + '.';
      }
      case 'press': el.focus(); return press(el, a.key);
      case 'select': {
        if (el.tagName !== 'SELECT') throw new Error(a.ref + ' is not a <select>. Click a custom dropdown open instead.');
        const wanted = (a.values || []).map(String);
        let matched = 0;
        for (const option of el.options) {
          option.selected = wanted.includes(option.value) || wanted.includes(clean(option.label));
          if (option.selected) matched++;
        }
        el.dispatchEvent(new Event('input', {bubbles: true}));
        el.dispatchEvent(new Event('change', {bubbles: true}));
        return 'Selected ' + matched + ' option(s) in ' + a.ref + '.';
      }
      case 'scroll': el.scrollBy(a.deltaX || 0, a.deltaY || 0); return 'Scrolled ' + a.ref + '.';
    }
    throw new Error('Unknown action ' + a.kind + '.');
  }
  function press(el, key) {
    if (!key) throw new Error('Provide a key, such as Enter.');
    const init = {key, bubbles: true, cancelable: true, composed: true};
    const allowed = el.dispatchEvent(new KeyboardEvent('keydown', init));
    if (allowed && key === 'Enter' && el.form && el.tagName === 'INPUT') el.form.requestSubmit();
    el.dispatchEvent(new KeyboardEvent('keyup', init));
    return 'Pressed ' + key + '.';
  }
  function matches(c) {
    if (c.url && !location.href.includes(c.url)) return false;
    if (c.selector && !document.querySelector(c.selector)) return false;
    if (c.text && !(document.body?.innerText || '').includes(c.text)) return false;
    return true;
  }
  return {snapshot, act, matches};
})();
)JS";

// Page world: forwards console errors and uncaught exceptions so agents can see them.
static NSString *const CONSOLE = @R"JS(
(() => {
  const post = (level, args) => {
    try {
      const text = args.map(a => a instanceof Error ? a.stack || a.message : typeof a === 'string' ? a : JSON.stringify(a)).join(' ');
      webkit.messageHandlers.kilnConsole.postMessage({level, text: String(text).slice(0, 2000)});
    } catch {}
  };
  for (const level of ['error', 'warn']) {
    const original = console[level];
    console[level] = function (...args) { post(level, args); return original.apply(this, args); };
  }
  addEventListener('error', e => post('error', [e.error || e.message]));
  addEventListener('unhandledrejection', e => post('error', ['Unhandled rejection:', e.reason]));
})();
)JS";

@interface KilnFlippedView : NSView
@end
@implementation KilnFlippedView
- (BOOL)isFlipped { return YES; }
@end

@interface KilnBrowser : NSObject <WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandler, NSTextFieldDelegate>
@property(nonatomic) uint64_t thread;
@property(nonatomic) uint64_t tab;
@property(nonatomic, copy) NSString *reportedTitle;
@property(nonatomic, copy) NSString *pendingAddress;
@property(nonatomic, strong) NSView *root;
@property(nonatomic, strong) WKWebView *web;
@property(nonatomic, strong) WKContentWorld *world;
@property(nonatomic, strong) NSView *addressBox;
@property(nonatomic, strong) NSTextField *address;
@property(nonatomic, strong) NSButton *back, *forward, *reload, *agent;
@property(nonatomic, strong) NSPopUpButton *viewportMenu;
@property(nonatomic, strong) NSView *toolbarLine, *progress, *stage;
@property(nonatomic, strong) NSStackView *placeholder, *banner;
@property(nonatomic, strong) NSTextField *placeholderTitle, *placeholderDetail, *bannerText;
@property(nonatomic, strong) NSButton *retry, *bannerButton;
@property(nonatomic, strong) NSImageView *spark;
@property(nonatomic) NSInteger preset;
@property(nonatomic) NSSize customSize;
@property(nonatomic) BOOL userControl;
@property(nonatomic) BOOL navigating;
@property(nonatomic) NSUInteger agentActivity;
@property(nonatomic, copy) NSString *error;
@property(nonatomic, strong) NSMutableArray<NSString *> *console;
@property(nonatomic, strong) NSMutableArray<void (^)(void)> *loadWaiters;
@property(nonatomic) KilnBrowserTheme theme;
@end

// Implemented by the app: tells the tab strip about titles and agent use.
enum { KILN_BROWSER_TITLE = 0, KILN_BROWSER_AGENT_USED = 1 };
extern void kiln_browser_event(uint32_t kind, uint64_t thread, uint64_t tab, const char *text);

// Browser tabs by tab id. Each belongs to one thread.
static NSMutableDictionary<NSNumber *, KilnBrowser *> *browsers(void) {
    static NSMutableDictionary *sessions;
    if (!sessions) sessions = [NSMutableDictionary dictionary];
    return sessions;
}

@implementation KilnBrowser
- (NSButton *)icon:(NSString *)symbol label:(NSString *)label action:(SEL)action {
    NSImage *image = [NSImage imageWithSystemSymbolName:symbol accessibilityDescription:label];
    NSButton *button = [NSButton buttonWithImage:image target:self action:action];
    button.bordered = NO;
    button.imagePosition = NSImageOnly;
    button.symbolConfiguration = [NSImageSymbolConfiguration configurationWithPointSize:13 weight:NSFontWeightMedium];
    button.toolTip = label;
    button.accessibilityLabel = label;
    button.translatesAutoresizingMaskIntoConstraints = NO;
    [button.widthAnchor constraintEqualToConstant:26].active = YES;
    [button.heightAnchor constraintEqualToConstant:26].active = YES;
    return button;
}
- (NSTextField *)label:(CGFloat)size weight:(NSFontWeight)weight {
    NSTextField *label = [NSTextField wrappingLabelWithString:@""];
    label.font = [NSFont systemFontOfSize:size weight:weight];
    label.alignment = NSTextAlignmentCenter;
    label.selectable = NO;
    return label;
}
- (instancetype)initWithThread:(uint64_t)thread {
    if (!(self = [super init])) return nil;
    self.thread = thread;
    self.console = [NSMutableArray array];
    self.loadWaiters = [NSMutableArray array];
    self.world = [WKContentWorld worldWithName:@"kiln"];
    self.root = [[KilnFlippedView alloc] initWithFrame:NSMakeRect(0, 0, 480, 720)];
    self.root.wantsLayer = YES;

    self.back = [self icon:@"chevron.left" label:@"Back" action:@selector(goBack:)];
    self.forward = [self icon:@"chevron.right" label:@"Forward" action:@selector(goForward:)];
    self.reload = [self icon:@"arrow.clockwise" label:@"Reload" action:@selector(reloadOrStop:)];
    self.back.enabled = self.forward.enabled = self.reload.enabled = NO;

    self.address = [[NSTextField alloc] initWithFrame:NSZeroRect];
    self.address.bezeled = NO;
    self.address.bordered = NO;
    self.address.drawsBackground = NO;
    self.address.focusRingType = NSFocusRingTypeNone;
    self.address.font = [NSFont systemFontOfSize:12];
    self.address.placeholderString = @"Enter a URL or port, e.g. localhost:3000";
    self.address.lineBreakMode = NSLineBreakByTruncatingTail;
    self.address.usesSingleLineMode = YES;
    self.address.target = self;
    self.address.action = @selector(submitAddress:);
    self.address.delegate = self;
    self.address.accessibilityLabel = @"Address";
    self.address.translatesAutoresizingMaskIntoConstraints = NO;
    self.addressBox = [[NSView alloc] initWithFrame:NSZeroRect];
    self.addressBox.wantsLayer = YES;
    self.addressBox.layer.cornerRadius = 7;
    self.addressBox.layer.borderWidth = 1;
    self.addressBox.translatesAutoresizingMaskIntoConstraints = NO;
    [self.addressBox addSubview:self.address];

    self.viewportMenu = [[NSPopUpButton alloc] initWithFrame:NSZeroRect pullsDown:YES];
    self.viewportMenu.bordered = NO;
    self.viewportMenu.toolTip = @"Viewport size";
    self.viewportMenu.accessibilityLabel = @"Viewport size";
    ((NSPopUpButtonCell *)self.viewportMenu.cell).arrowPosition = NSPopUpNoArrow;
    NSMenuItem *title = [[NSMenuItem alloc] initWithTitle:@"" action:nil keyEquivalent:@""];
    title.image = [NSImage imageWithSystemSymbolName:@"macbook.and.iphone" accessibilityDescription:@"Viewport size"];
    [self.viewportMenu.menu addItem:title];
    for (NSInteger i = 0; i < PRESETS; i++) {
        NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:PRESET_NAMES[i] action:@selector(choosePreset:) keyEquivalent:@""];
        item.target = self;
        item.tag = i;
        [self.viewportMenu.menu addItem:item];
    }
    self.viewportMenu.translatesAutoresizingMaskIntoConstraints = NO;
    [self.viewportMenu.widthAnchor constraintEqualToConstant:30].active = YES;

    self.agent = [self icon:@"cursorarrow.rays" label:@"" action:@selector(toggleControl:)];

    NSStackView *toolbar = [NSStackView stackViewWithViews:@[self.back, self.forward, self.reload, self.addressBox, self.viewportMenu, self.agent]];
    toolbar.spacing = 2;
    [toolbar setCustomSpacing:6 afterView:self.reload];
    [toolbar setCustomSpacing:6 afterView:self.addressBox];
    toolbar.edgeInsets = NSEdgeInsetsMake(0, 8, 0, 8);
    toolbar.translatesAutoresizingMaskIntoConstraints = NO;
    [self.addressBox setContentHuggingPriority:1 forOrientation:NSLayoutConstraintOrientationHorizontal];
    [self.addressBox setContentCompressionResistancePriority:1 forOrientation:NSLayoutConstraintOrientationHorizontal];
    [self.address setContentCompressionResistancePriority:1 forOrientation:NSLayoutConstraintOrientationHorizontal];

    self.toolbarLine = [[NSView alloc] initWithFrame:NSZeroRect];
    self.toolbarLine.wantsLayer = YES;
    self.toolbarLine.translatesAutoresizingMaskIntoConstraints = NO;
    self.progress = [[NSView alloc] initWithFrame:NSZeroRect];
    self.progress.wantsLayer = YES;
    self.progress.hidden = YES;

    self.stage = [[KilnFlippedView alloc] initWithFrame:NSZeroRect];
    self.stage.wantsLayer = YES;
    self.stage.translatesAutoresizingMaskIntoConstraints = NO;
    self.stage.postsFrameChangedNotifications = YES;
    [[NSNotificationCenter defaultCenter] addObserver:self selector:@selector(layoutViewport)
        name:NSViewFrameDidChangeNotification object:self.stage];

    WKWebViewConfiguration *config = [[WKWebViewConfiguration alloc] init];
    // Each thread gets its own session; cookies and storage end with it.
    config.websiteDataStore = [WKWebsiteDataStore nonPersistentDataStore];
    WKUserContentController *content = config.userContentController;
    [content addUserScript:[[WKUserScript alloc] initWithSource:AUTOMATION injectionTime:WKUserScriptInjectionTimeAtDocumentStart
        forMainFrameOnly:YES inContentWorld:self.world]];
    [content addUserScript:[[WKUserScript alloc] initWithSource:CONSOLE injectionTime:WKUserScriptInjectionTimeAtDocumentStart
        forMainFrameOnly:YES]];
    [content addScriptMessageHandler:self name:@"kilnConsole"];
    self.web = [[WKWebView alloc] initWithFrame:NSZeroRect configuration:config];
    self.web.navigationDelegate = self;
    self.web.UIDelegate = self;
    self.web.wantsLayer = YES;
    self.web.hidden = YES;
    for (NSString *key in @[@"estimatedProgress", @"loading", @"canGoBack", @"canGoForward", @"URL", @"title"])
        [self.web addObserver:self forKeyPath:key options:0 context:NULL];
    [self.stage addSubview:self.web];

    self.placeholderTitle = [self label:13 weight:NSFontWeightSemibold];
    self.placeholderDetail = [self label:12 weight:NSFontWeightRegular];
    self.retry = [NSButton buttonWithTitle:@"Try again" target:self action:@selector(reloadOrStop:)];
    self.retry.controlSize = NSControlSizeSmall;
    self.placeholder = [NSStackView stackViewWithViews:@[self.placeholderTitle, self.placeholderDetail, self.retry]];
    self.placeholder.orientation = NSUserInterfaceLayoutOrientationVertical;
    self.placeholder.spacing = 6;
    [self.placeholder setCustomSpacing:12 afterView:self.placeholderDetail];
    self.placeholder.translatesAutoresizingMaskIntoConstraints = NO;
    [self.stage addSubview:self.placeholder];

    NSImageView *spark = [NSImageView imageViewWithImage:[NSImage imageWithSystemSymbolName:@"cursorarrow.rays" accessibilityDescription:nil]];
    self.spark = spark;
    self.bannerText = [NSTextField labelWithString:@"Agent is using the browser"];
    self.bannerText.font = [NSFont systemFontOfSize:12 weight:NSFontWeightMedium];
    self.bannerButton = [NSButton buttonWithTitle:@"Take control" target:self action:@selector(toggleControl:)];
    self.bannerButton.controlSize = NSControlSizeSmall;
    self.bannerButton.bezelStyle = NSBezelStyleRounded;
    self.banner = [NSStackView stackViewWithViews:@[spark, self.bannerText, self.bannerButton]];
    self.banner.spacing = 8;
    self.banner.edgeInsets = NSEdgeInsetsMake(6, 12, 6, 6);
    self.banner.wantsLayer = YES;
    self.banner.layer.cornerRadius = 15;
    self.banner.layer.borderWidth = 1;
    self.banner.hidden = YES;
    self.banner.translatesAutoresizingMaskIntoConstraints = NO;
    [self.stage addSubview:self.banner];

    for (NSView *view in @[toolbar, self.toolbarLine, self.stage]) [self.root addSubview:view];
    [self.root addSubview:self.progress];
    [NSLayoutConstraint activateConstraints:@[
        [toolbar.topAnchor constraintEqualToAnchor:self.root.topAnchor],
        [toolbar.leadingAnchor constraintEqualToAnchor:self.root.leadingAnchor],
        [toolbar.trailingAnchor constraintEqualToAnchor:self.root.trailingAnchor],
        [toolbar.heightAnchor constraintEqualToConstant:40],
        [self.addressBox.heightAnchor constraintEqualToConstant:26],
        [self.address.leadingAnchor constraintEqualToAnchor:self.addressBox.leadingAnchor constant:9],
        [self.address.trailingAnchor constraintEqualToAnchor:self.addressBox.trailingAnchor constant:-9],
        [self.address.centerYAnchor constraintEqualToAnchor:self.addressBox.centerYAnchor],
        [self.toolbarLine.topAnchor constraintEqualToAnchor:toolbar.bottomAnchor],
        [self.toolbarLine.leadingAnchor constraintEqualToAnchor:self.root.leadingAnchor],
        [self.toolbarLine.trailingAnchor constraintEqualToAnchor:self.root.trailingAnchor],
        [self.toolbarLine.heightAnchor constraintEqualToConstant:1],
        [self.stage.topAnchor constraintEqualToAnchor:self.toolbarLine.bottomAnchor],
        [self.stage.leadingAnchor constraintEqualToAnchor:self.root.leadingAnchor],
        [self.stage.trailingAnchor constraintEqualToAnchor:self.root.trailingAnchor],
        [self.stage.bottomAnchor constraintEqualToAnchor:self.root.bottomAnchor],
        [self.placeholder.centerXAnchor constraintEqualToAnchor:self.stage.centerXAnchor],
        [self.placeholder.centerYAnchor constraintEqualToAnchor:self.stage.centerYAnchor constant:-20],
        [self.placeholder.widthAnchor constraintLessThanOrEqualToConstant:300],
        [self.placeholder.leadingAnchor constraintGreaterThanOrEqualToAnchor:self.stage.leadingAnchor constant:24],
        [self.banner.centerXAnchor constraintEqualToAnchor:self.stage.centerXAnchor],
        [self.banner.bottomAnchor constraintEqualToAnchor:self.stage.bottomAnchor constant:-14],
    ]];
    [self.root layoutSubtreeIfNeeded];
    [self layoutViewport];
    [self refresh];
    return self;
}

#pragma mark Appearance and layout

- (void)applyTheme:(KilnBrowserTheme)theme {
    self.theme = theme;
    BOOL dark = color(theme.window).brightnessComponent < 0.5;
    self.root.appearance = [NSAppearance appearanceNamed:dark ? NSAppearanceNameDarkAqua : NSAppearanceNameAqua];
    self.root.layer.backgroundColor = color(theme.window).CGColor;
    self.addressBox.layer.backgroundColor = color(theme.fill).CGColor;
    self.addressBox.layer.borderColor = color(self.address.currentEditor ? theme.accent : theme.border).CGColor;
    self.toolbarLine.layer.backgroundColor = color(theme.border).CGColor;
    self.progress.layer.backgroundColor = color(theme.accent).CGColor;
    self.stage.layer.backgroundColor = color(self.preset ? theme.fill : theme.window).CGColor;
    self.web.layer.borderColor = color(theme.border).CGColor;
    self.address.textColor = color(theme.text);
    self.placeholderTitle.textColor = color(theme.text);
    self.placeholderDetail.textColor = color(theme.muted);
    self.banner.layer.backgroundColor = color(theme.window).CGColor;
    self.banner.layer.borderColor = color(theme.border).CGColor;
    self.bannerText.textColor = color(theme.text);
    self.spark.contentTintColor = color(theme.accent);
    self.viewportMenu.contentTintColor = color(theme.muted);
    for (NSButton *button in @[self.back, self.forward, self.reload])
        button.contentTintColor = color(theme.muted);
    [self refresh];
}

// Presets keep the page's CSS viewport at the device size and scale it down to fit the panel.
- (void)layoutViewport {
    NSRect area = NSInsetRect(self.stage.bounds, self.preset ? 12 : 0, self.preset ? 12 : 0);
    NSSize size = self.preset ? PRESET_SIZES[self.preset] : self.customSize;
    if (size.width <= 0 || size.height <= 0 || area.size.width <= 0) {
        self.web.pageZoom = 1;
        self.web.frame = self.stage.bounds;
        self.web.layer.borderWidth = 0;
        return;
    }
    CGFloat scale = MIN(1, MIN(area.size.width / size.width, area.size.height / size.height));
    NSSize shown = NSMakeSize(round(size.width * scale), round(size.height * scale));
    // Derive the zoom from the rounded width so the page sees the exact device width.
    self.web.pageZoom = shown.width / size.width;
    self.web.frame = NSMakeRect(floor(NSMidX(area) - shown.width / 2), NSMinY(area), shown.width, shown.height);
    self.web.layer.borderWidth = 1;
}

- (void)layoutProgress {
    NSRect line = self.toolbarLine.frame;
    double fraction = MAX(0.08, self.web.estimatedProgress);
    self.progress.frame = NSMakeRect(0, NSMinY(line) - 1, line.size.width * fraction, 2);
    self.progress.hidden = !self.web.loading;
}

- (void)refresh {
    BOOL loading = self.web.loading;
    self.back.enabled = self.web.canGoBack;
    self.forward.enabled = self.web.canGoForward;
    self.reload.enabled = self.web.URL != nil || self.error != nil;
    self.reload.image = [NSImage imageWithSystemSymbolName:loading ? @"xmark" : @"arrow.clockwise"
                                    accessibilityDescription:loading ? @"Stop" : @"Reload"];
    self.reload.toolTip = self.reload.accessibilityLabel = loading ? @"Stop" : @"Reload";
    if (!self.address.currentEditor) self.address.stringValue = self.web.URL.absoluteString ?: @"";

    BOOL empty = self.web.URL == nil && !loading;
    self.web.hidden = empty || self.error != nil;
    self.placeholder.hidden = !(empty || self.error);
    self.retry.hidden = self.error == nil;
    if (self.error) {
        self.placeholderTitle.stringValue = @"This page couldn’t load";
        self.placeholderDetail.stringValue = self.error;
    } else {
        self.placeholderTitle.stringValue = @"No page open";
        self.placeholderDetail.stringValue = @"Enter a URL above, or ask the agent to open your dev server. Browsing data stays in this thread and is discarded when Kiln quits.";
    }

    NSString *symbol = self.userControl ? @"hand.raised" : @"cursorarrow.rays";
    self.agent.image = [NSImage imageWithSystemSymbolName:symbol accessibilityDescription:nil];
    self.agent.contentTintColor = color(self.agentActivity && !self.userControl ? self.theme.accent : self.theme.muted);
    self.agent.toolTip = self.agent.accessibilityLabel = self.userControl
        ? @"You have control. Click to let the agent use this browser."
        : @"The agent can use this browser. Click to take control.";
    self.banner.hidden = !self.agentActivity || self.userControl;
    [self layoutProgress];
}

- (void)observeValueForKeyPath:(NSString *)keyPath ofObject:(id)object change:(NSDictionary *)change context:(void *)context {
    [self refresh];
    NSString *title = self.web.title.length ? self.web.title : self.web.URL.host ?: @"";
    if ([keyPath isEqualToString:@"URL"] || ![title isEqualToString:self.reportedTitle ?: @""]) {
        self.reportedTitle = title;
        kiln_browser_event(KILN_BROWSER_TITLE, self.thread, self.tab, title.UTF8String);
    }
}

#pragma mark User actions

- (void)submitAddress:(id)sender {
    NSURL *url = typedURL(self.address.stringValue);
    if (!url) { self.error = @"Enter an HTTP or HTTPS address."; [self refresh]; return; }
    [self.root.window makeFirstResponder:self.web];
    [self load:url];
}
- (void)load:(NSURL *)url {
    self.error = nil;
    self.navigating = YES;
    self.pendingAddress = url.absoluteString;
    [self.web loadRequest:[NSURLRequest requestWithURL:url]];
    [self refresh];
}
- (void)goBack:(id)sender { [self.web goBack]; }
- (void)goForward:(id)sender { [self.web goForward]; }
- (void)reloadOrStop:(id)sender {
    if (self.web.loading) { [self.web stopLoading]; return; }
    NSURL *failed = self.error ? typedURL(self.address.stringValue) : nil;
    self.error = nil;
    if (failed) [self load:failed]; else [self.web reload];
    [self refresh];
}
- (void)choosePreset:(NSMenuItem *)item {
    self.preset = item.tag;
    self.customSize = NSZeroSize;
    for (NSMenuItem *other in self.viewportMenu.menu.itemArray)
        other.state = other.action && other.tag == self.preset ? NSControlStateValueOn : NSControlStateValueOff;
    [self applyTheme:self.theme];
    [self layoutViewport];
}
- (void)toggleControl:(id)sender {
    self.userControl = !self.userControl;
    [self refresh];
}
- (void)controlTextDidBeginEditing:(NSNotification *)notification { [self applyTheme:self.theme]; }
- (void)controlTextDidEndEditing:(NSNotification *)notification { [self applyTheme:self.theme]; }

#pragma mark WebKit delegates

- (void)finishWaiters {
    self.navigating = NO;
    NSArray *waiters = [self.loadWaiters copy];
    [self.loadWaiters removeAllObjects];
    for (void (^waiter)(void) in waiters) waiter();
}
- (void)webView:(WKWebView *)web didStartProvisionalNavigation:(WKNavigation *)navigation {
    self.error = nil;
    self.navigating = YES;
    [self refresh];
}
- (void)webView:(WKWebView *)web didFinishNavigation:(WKNavigation *)navigation {
    [self refresh];
    [self finishWaiters];
}
- (void)webView:(WKWebView *)web didFailProvisionalNavigation:(WKNavigation *)navigation withError:(NSError *)error {
    if (error.code != NSURLErrorCancelled) {
        self.error = error.localizedDescription;
        [self logConsole:[@"Navigation failed: " stringByAppendingString:error.localizedDescription] level:@"error"];
    }
    [self refresh];
    [self finishWaiters];
}
- (void)webView:(WKWebView *)web didFailNavigation:(WKNavigation *)navigation withError:(NSError *)error {
    [self webView:web didFailProvisionalNavigation:navigation withError:error];
}
- (void)webView:(WKWebView *)web decidePolicyForNavigationAction:(WKNavigationAction *)action decisionHandler:(void (^)(WKNavigationActionPolicy))decide {
    NSString *scheme = action.request.URL.scheme.lowercaseString;
    BOOL allowed = browserURL(action.request.URL) || [scheme isEqualToString:@"about"] ||
                   [scheme isEqualToString:@"data"] || [scheme isEqualToString:@"blob"];
    decide(allowed ? WKNavigationActionPolicyAllow : WKNavigationActionPolicyCancel);
}
- (WKWebView *)webView:(WKWebView *)web createWebViewWithConfiguration:(WKWebViewConfiguration *)config forNavigationAction:(WKNavigationAction *)action windowFeatures:(WKWindowFeatures *)features {
    // Pop-ups open in place; the panel has a single page.
    if (browserURL(action.request.URL)) [web loadRequest:action.request];
    return nil;
}
- (void)webView:(WKWebView *)web requestMediaCapturePermissionForOrigin:(WKSecurityOrigin *)origin initiatedByFrame:(WKFrameInfo *)frame type:(WKMediaCaptureType)type decisionHandler:(void (^)(WKPermissionDecision))decide {
    decide(WKPermissionDecisionDeny);
}
- (void)webViewWebContentProcessDidTerminate:(WKWebView *)web {
    self.error = @"The page stopped unexpectedly.";
    [self refresh];
    [self finishWaiters];
}
- (void)logConsole:(NSString *)text level:(NSString *)level {
    [self.console addObject:[NSString stringWithFormat:@"[%@] %@", level, text]];
    if (self.console.count > CONSOLE_LIMIT) [self.console removeObjectAtIndex:0];
}
- (void)userContentController:(WKUserContentController *)controller didReceiveScriptMessage:(WKScriptMessage *)message {
    NSDictionary *body = message.body;
    if (![body isKindOfClass:NSDictionary.class]) return;
    NSString *level = [body[@"level"] isKindOfClass:NSString.class] ? body[@"level"] : @"log";
    NSString *text = [body[@"text"] isKindOfClass:NSString.class] ? body[@"text"] : @"";
    [self logConsole:text level:level];
}

- (void)close {
    [self.web stopLoading];
    for (NSString *key in @[@"estimatedProgress", @"loading", @"canGoBack", @"canGoForward", @"URL", @"title"])
        [self.web removeObserver:self forKeyPath:key];
    [self.web.configuration.userContentController removeScriptMessageHandlerForName:@"kilnConsole"];
    self.web.navigationDelegate = nil;
    self.web.UIDelegate = nil;
    [self.root removeFromSuperview];
    [[NSNotificationCenter defaultCenter] removeObserver:self];
    [self finishWaiters];
}

#pragma mark Agent commands

- (NSDictionary *)status {
    NSSize size = self.preset ? PRESET_SIZES[self.preset] : self.customSize;
    if (size.width <= 0) size = self.web.frame.size;
    NSMutableDictionary *status = [@{
        @"url": self.web.URL.absoluteString ?: @"",
        @"title": self.web.title ?: @"",
        @"loading": @(self.web.loading),
        @"canGoBack": @(self.web.canGoBack),
        @"canGoForward": @(self.web.canGoForward),
        @"viewport": @{@"width": @(round(size.width)), @"height": @(round(size.height))},
        @"control": self.userControl ? @"user" : @"agent",
        @"tab": @(self.tab),
    } mutableCopy];
    if (self.error) status[@"error"] = self.error;
    return status;
}

- (void)afterLoad:(NSTimeInterval)timeout then:(void (^)(void))done {
    if (!self.navigating && !self.web.loading) { done(); return; }
    __block BOOL called = NO;
    // The title and DOM settle just after WebKit reports the load finished.
    void (^once)(void) = ^{
        if (called) return;
        called = YES;
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 100 * NSEC_PER_MSEC), dispatch_get_main_queue(), done);
    };
    [self.loadWaiters addObject:once];
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(timeout * NSEC_PER_SEC)), dispatch_get_main_queue(), once);
}

- (void)script:(NSString *)body arguments:(NSDictionary *)arguments world:(WKContentWorld *)world reply:(void (^)(id, NSString *))reply {
    [self.web callAsyncJavaScript:body arguments:arguments inFrame:nil inContentWorld:world completionHandler:^(id value, NSError *error) {
        NSString *message = error.userInfo[@"WKJavaScriptExceptionMessage"] ?: error.localizedDescription;
        reply(value, error ? message : nil);
    }];
}

- (void)markAgentActivity {
    NSUInteger mark = ++self.agentActivity;
    [self refresh];
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 4 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
        if (self.agentActivity == mark) { self.agentActivity = 0; [self refresh]; }
    });
}

- (void)snapshot:(BOOL)image reply:(KilnReply)reply {
    NSMutableDictionary *result = [@{@"status": [self status]} mutableCopy];
    if (self.console.count) {
        result[@"console"] = [self.console copy];
        [self.console removeAllObjects];
    }
    void (^capture)(void) = ^{
        if (!image || self.web.hidden) { reply(result); return; }
        WKSnapshotConfiguration *config = [[WKSnapshotConfiguration alloc] init];
        config.snapshotWidth = @(MIN(self.web.bounds.size.width, 1280));
        [self.web takeSnapshotWithConfiguration:config completionHandler:^(NSImage *shot, NSError *error) {
            CGImageRef cg = [shot CGImageForProposedRect:NULL context:nil hints:nil];
            if (cg) {
                NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithCGImage:cg];
                NSData *png = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
                result[@"image"] = [png base64EncodedStringWithOptions:0];
            } else {
                result[@"imageError"] = error.localizedDescription ?: @"The page could not be captured.";
            }
            reply(result);
        }];
    };
    if (!self.web.URL || self.web.hidden) { capture(); return; }
    [self script:@"return kiln.snapshot(20000)" arguments:@{} world:self.world reply:^(id tree, NSString *error) {
        if ([tree isKindOfClass:NSString.class]) result[@"page"] = tree;
        else if (error) result[@"pageError"] = error;
        capture();
    }];
}

- (void)waitFor:(NSDictionary *)conditions until:(NSDate *)deadline reply:(KilnReply)reply {
    [self script:@"return kiln.matches(c)" arguments:@{@"c": conditions} world:self.world reply:^(id matched, NSString *error) {
        if ([matched isEqual:@YES]) { reply(@{@"text": @"Conditions met.", @"status": [self status]}); return; }
        if (deadline.timeIntervalSinceNow <= 0) {
            reply(@{@"error": error ?: @"Timed out before the conditions matched.", @"status": [self status]});
            return;
        }
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 150 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{
            [self waitFor:conditions until:deadline reply:reply];
        });
    }];
}

- (void)run:(NSDictionary *)args reply:(KilnReply)reply {
    NSString *action = [args[@"action"] isKindOfClass:NSString.class] ? args[@"action"] : @"";
    if ([action isEqual:@"status"]) { reply(@{@"status": [self status]}); return; }
    if ([action isEqual:@"snapshot"]) { [self snapshot:[args[@"image"] isEqual:@YES] reply:reply]; return; }
    if ([action isEqual:@"wait_for"]) {
        NSMutableDictionary *conditions = [NSMutableDictionary dictionary];
        for (NSString *key in @[@"text", @"selector", @"url"])
            if ([args[key] isKindOfClass:NSString.class]) conditions[key] = args[key];
        if (!conditions.count) { reply(@{@"error": @"Provide text, selector, or url to wait for."}); return; }
        double ms = [args[@"timeout_ms"] isKindOfClass:NSNumber.class] ? [args[@"timeout_ms"] doubleValue] : 10000;
        [self waitFor:conditions until:[NSDate dateWithTimeIntervalSinceNow:MIN(MAX(ms, 0), 30000) / 1000] reply:reply];
        return;
    }
    if (self.userControl) {
        reply(@{@"error": @"The user has taken control of this browser. Ask them to hand it back before acting."});
        return;
    }
    [self markAgentActivity];
    if ([action isEqual:@"navigate"]) {
        NSString *history = args[@"history"];
        if ([history isEqual:@"back"]) self.navigating = [self.web goBack] != nil;
        else if ([history isEqual:@"forward"]) self.navigating = [self.web goForward] != nil;
        else if ([history isEqual:@"reload"]) self.navigating = [self.web reload] != nil;
        else {
            NSURL *url = [args[@"url"] isKindOfClass:NSString.class] ? typedURL(args[@"url"]) : nil;
            if (!url) { reply(@{@"error": @"Provide an HTTP or HTTPS URL, or history: back, forward, or reload."}); return; }
            [self load:url];
        }
        // Give WebKit a moment to start, so loading reflects the new navigation.
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 50 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{
            [self afterLoad:15 then:^{ reply(@{@"status": [self status]}); }];
        });
    } else if ([action isEqual:@"act"]) {
        [self script:@"return kiln.act(a)" arguments:@{@"a": args} world:self.world reply:^(id text, NSString *error) {
            dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 150 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{
                [self afterLoad:10 then:^{
                    reply(error ? @{@"error": error, @"status": [self status]}
                                : @{@"text": [text description] ?: @"Done.", @"status": [self status]});
                }];
            });
        }];
    } else if ([action isEqual:@"evaluate"]) {
        NSString *body = args[@"script"];
        if (![body isKindOfClass:NSString.class] || body.length > 32000) { reply(@{@"error": @"Provide a script of at most 32000 characters."}); return; }
        NSString *wrapped = [NSString stringWithFormat:@"const value = await (async () => {\n%@\n})();\nreturn JSON.stringify(value === undefined ? null : value);", body];
        [self script:wrapped arguments:@{} world:WKContentWorld.pageWorld reply:^(id value, NSString *error) {
            if (error) { reply(@{@"error": error}); return; }
            NSString *text = [value isKindOfClass:NSString.class] ? value : @"null";
            reply(@{@"text": text.length > 64000 ? [[text substringToIndex:64000] stringByAppendingString:@"…"] : text});
        }];
    } else if ([action isEqual:@"resize"]) {
        NSDictionary *names = @{@"fill": @0, @"phone": @1, @"tablet": @2, @"desktop": @3};
        NSNumber *preset = [args[@"preset"] isKindOfClass:NSString.class] ? names[args[@"preset"]] : nil;
        double width = [args[@"width"] doubleValue], height = [args[@"height"] doubleValue];
        if (preset) {
            NSMenuItem *item = [self.viewportMenu.menu itemAtIndex:preset.integerValue + 1];
            [self choosePreset:item];
        } else if (width >= 200 && height >= 200 && width <= 4000 && height <= 4000) {
            [self choosePreset:[self.viewportMenu.menu itemAtIndex:1]];
            self.customSize = NSMakeSize(width, height);
            [self layoutViewport];
        } else { reply(@{@"error": @"Provide a preset (fill, phone, tablet, desktop) or a width and height from 200 to 4000."}); return; }
        reply(@{@"status": [self status]});
    } else reply(@{@"error": @"Unknown browser action."});
}
@end

static uint64_t lastTab = 0;
// The tab an agent addresses by default in each thread: the one it last used, else the one last shown.
static NSMutableDictionary<NSNumber *, NSNumber *> *agentTabs(void) {
    static NSMutableDictionary *tabs;
    if (!tabs) tabs = [NSMutableDictionary dictionary];
    return tabs;
}
static NSMutableDictionary<NSNumber *, NSNumber *> *shownTabs(void) {
    static NSMutableDictionary *tabs;
    if (!tabs) tabs = [NSMutableDictionary dictionary];
    return tabs;
}

uint64_t kiln_browser_create(uint64_t thread) {
    KilnBrowser *browser = [[KilnBrowser alloc] initWithThread:thread];
    browser.tab = ++lastTab;
    browsers()[@(browser.tab)] = browser;
    return browser.tab;
}

void kiln_browser_restore(uint64_t tab, const char *address) {
    NSURL *url = typedURL([NSString stringWithUTF8String:address]);
    if (url) [browsers()[@(tab)] load:url];
}

const char *kiln_browser_url(uint64_t tab) {
    KilnBrowser *browser = browsers()[@(tab)];
    return (browser.web.URL.absoluteString ?: browser.pendingAddress ?: @"").UTF8String;
}

static NSArray<KilnBrowser *> *threadBrowsers(uint64_t thread) {
    NSMutableArray *list = [NSMutableArray array];
    for (NSNumber *tab in [browsers().allKeys sortedArrayUsingSelector:@selector(compare:)])
        if (browsers()[tab].thread == thread) [list addObject:browsers()[tab]];
    return list;
}

// GPUI only handles keys while its own view is first responder. A click on the web view or the
// address field takes that away, and GPUI never asks for it back, so give it back on any click
// outside a browser and whenever a browser that holds focus is hidden.
static NSHashTable<NSView *> *hosts(void) {
    static NSHashTable *views;
    if (!views) views = [NSHashTable weakObjectsHashTable];
    return views;
}

static void focusHost(NSView *host) {
    if (host.window && host.window.firstResponder != host) [host.window makeFirstResponder:host];
}

static void watchHost(NSView *host) {
    if ([hosts() containsObject:host]) return;
    [hosts() addObject:host];
    static id monitor;
    if (monitor) return;
    NSEventMask mask = NSEventMaskLeftMouseDown | NSEventMaskRightMouseDown | NSEventMaskOtherMouseDown;
    monitor = [NSEvent addLocalMonitorForEventsMatchingMask:mask handler:^NSEvent *(NSEvent *event) {
        for (NSView *view in hosts()) {
            if (view.window != event.window) continue;
            NSPoint point = view.superview ? [view.superview convertPoint:event.locationInWindow fromView:nil]
                                           : event.locationInWindow;
            if ([view hitTest:point] == view) focusHost(view);
        }
        return event;
    }];
}

// GPUI reserves this rectangle; AppKit hosts WebKit inside the same window.
void kiln_browser_attach(uint64_t tab, void *view, double x, double y, double width, double height,
                         const KilnBrowserTheme *theme) {
    NSView *parent = (__bridge NSView *)view;
    KilnBrowser *browser = browsers()[@(tab)];
    if (!browser) return;
    shownTabs()[@(browser.thread)] = @(tab);
    KilnBrowserTheme current = browser.theme;
    if (memcmp(&current, theme, sizeof current)) [browser applyTheme:*theme];
    watchHost(parent);
    if (browser.root.superview != parent) [parent addSubview:browser.root];
    NSRect frame = NSMakeRect(x, parent.isFlipped ? y : parent.bounds.size.height - y - height, width, height);
    if (!NSEqualRects(browser.root.frame, frame)) browser.root.frame = frame;
    browser.root.hidden = NO;
}

void kiln_browser_hide(void *view) {
    NSView *parent = (__bridge NSView *)view;
    for (KilnBrowser *browser in browsers().allValues) {
        if (browser.root.superview == parent) browser.root.hidden = YES;
    }
    // GPUI hides every browser each frame and shows the visible one again while painting,
    // so only after the frame can a hidden browser be told from a shown one.
    dispatch_async(dispatch_get_main_queue(), ^{
        NSResponder *focus = parent.window.firstResponder;
        if (![focus isKindOfClass:NSView.class]) return;
        for (KilnBrowser *browser in browsers().allValues)
            if (browser.root.superview == parent && browser.root.hidden && [(NSView *)focus isDescendantOf:browser.root])
                focusHost(parent);
    });
}

void kiln_browser_close(uint64_t tab) {
    KilnBrowser *browser = browsers()[@(tab)];
    if (!browser) return;
    [browser close];
    [browsers() removeObjectForKey:@(tab)];
    for (NSMutableDictionary *tabs in @[agentTabs(), shownTabs()])
        if ([tabs[@(browser.thread)] isEqual:@(tab)]) [tabs removeObjectForKey:@(browser.thread)];
}

void kiln_browser_close_thread(uint64_t thread) {
    for (KilnBrowser *browser in threadBrowsers(thread)) kiln_browser_close(browser.tab);
}

// Pick the tab a request addresses, opening one when the thread has none.
static KilnBrowser *target(uint64_t thread, NSDictionary *args, NSString **error) {
    if ([args[@"tab"] isKindOfClass:NSNumber.class]) {
        KilnBrowser *browser = browsers()[args[@"tab"]];
        if (browser.thread == thread) return browser;
        *error = @"No browser tab with that id in this thread. Call browser_status to list tabs.";
        return nil;
    }
    if ([args[@"new_tab"] isEqual:@YES]) return browsers()[@(kiln_browser_create(thread))];
    for (NSNumber *tab in @[agentTabs()[@(thread)] ?: @0, shownTabs()[@(thread)] ?: @0]) {
        KilnBrowser *browser = browsers()[tab];
        if (browser.thread == thread) return browser;
    }
    return threadBrowsers(thread).lastObject ?: browsers()[@(kiln_browser_create(thread))];
}

// Requests arrive off the main thread; WebKit stays on AppKit's thread. The reply is one JSON line.
void kiln_browser_command(uint64_t thread, const uint8_t *bytes, size_t len,
                          void *context, void (*callback)(void *, const char *)) {
    NSData *data = [NSData dataWithBytes:bytes length:len];
    dispatch_async(dispatch_get_main_queue(), ^{
        void (^reply)(NSDictionary *) = ^(NSDictionary *result) {
            NSMutableDictionary *full = [result mutableCopy];
            NSMutableArray *tabs = [NSMutableArray array];
            for (KilnBrowser *browser in threadBrowsers(thread))
                [tabs addObject:@{@"tab": @(browser.tab), @"url": browser.web.URL.absoluteString ?: @"", @"title": browser.web.title ?: @""}];
            if (result[@"status"]) full[@"tabs"] = tabs;
            NSData *json = [NSJSONSerialization dataWithJSONObject:full options:0 error:nil];
            NSString *text = json ? [[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding] : @"{\"error\":\"Unencodable result\"}";
            callback(context, text.UTF8String);
        };
        NSDictionary *args = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
        if (![args isKindOfClass:NSDictionary.class]) { reply(@{@"error": @"Invalid browser arguments."}); return; }
        NSString *error = nil;
        KilnBrowser *browser = target(thread, args, &error);
        if (!browser) { reply(@{@"error": error}); return; }
        agentTabs()[@(thread)] = @(browser.tab);
        kiln_browser_event(KILN_BROWSER_AGENT_USED, thread, browser.tab, "");
        [browser run:args reply:reply];
    });
}
