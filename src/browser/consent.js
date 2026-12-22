// Runs isolated in every frame of the page. Connects autoconsent with crumbscan: messages
// go into an inbox that crumbscan empties regularly.
globalThis.crumbscanInbox = [];
// autoconsent starts only once per page. But we search again after the click.
delete globalThis.autoconsentReceiveMessage;
globalThis.autoconsentSendMessage = async (message) => {
    if (message.type !== 'init') {
        crumbscanInbox.push(message);
        return;
    }
    const config = {
        enabled: true,
        autoAction: CRUMBSCAN.action,
        detectRetries: CRUMBSCAN.retries,
        enablePrehide: false,
        // These rules only hide the banner. That would not be a decision.
        enableCosmeticRules: false,
        heuristicMode: CRUMBSCAN.action === 'optOut' ? 'reject' : 'off',
        enableHeuristicHitTest: true,
    };
    setTimeout(() => autoconsentReceiveMessage({ type: 'initResp', config, rules: CRUMBSCAN.rules }));
};

// Some banners check whether a click is real and ignore it otherwise. So we remember the
// clicked button. If it is still there afterwards, crumbscan clicks it with the mouse.
globalThis.crumbscanScriptClick ??= HTMLElement.prototype.click;
HTMLElement.prototype.click = function () {
    globalThis.crumbscanButton = this;
    crumbscanScriptClick.call(this);
};
globalThis.crumbscanIsOpen = () => {
    const button = globalThis.crumbscanButton;
    if (!button?.isConnected) return false;
    const { width, height } = button.getBoundingClientRect();
    return width > 0 && height > 0 && button.checkVisibility({ opacityProperty: true, visibilityProperty: true });
};
// Returns the button only if nothing covers it. Otherwise the mouse would hit something else.
globalThis.crumbscanTarget = () => {
    const button = globalThis.crumbscanButton;
    if (!crumbscanIsOpen()) return null;
    button.scrollIntoView({ block: 'center', behavior: 'instant' });
    const { x, y, width, height } = button.getBoundingClientRect();
    const hit = button.getRootNode().elementFromPoint(x + width / 2, y + height / 2);
    return button === hit || button.contains(hit) ? button : null;
};
