// Permission is requested directly from a tap, before any asynchronous work.
export function pushSupport(win = window, nav = navigator) {
  if (!win.isSecureContext) return 'Open Yinz over HTTPS to enable notifications.';
  const ios = /iPad|iPhone|iPod/.test(nav.userAgent) || (nav.platform === 'MacIntel' && nav.maxTouchPoints > 1);
  if (ios && !nav.standalone && !win.matchMedia('(display-mode: standalone)').matches) {
    return 'To receive notifications on iPhone or iPad, use Share → Add to Home Screen, then open Yinz from its icon.';
  }
  if (!nav.serviceWorker || !win.PushManager || !win.Notification) return 'This browser does not support push notifications. On iPhone or iPad, use iOS 16.4 or later.';
  return '';
}
export function publicKeyBytes(value) {
  const text = atob(value.replace(/-/g, '+').replace(/_/g, '/'));
  return Uint8Array.from(text, (char) => char.charCodeAt(0));
}
export function registerWorker(nav = navigator) {
  return nav.serviceWorker.register('/static/sw.js', { scope: '/', updateViaCache: 'none' });
}
export class PushPermissionError extends Error {
  constructor() {
    super('Notifications are blocked. Allow notifications for Yinz in your device settings.');
  }
}

export function createPush({ api, nav = navigator, win = window, register = () => registerWorker(nav) }) {
  let registration;
  function worker() {
    registration ??= Promise.resolve().then(register).catch((error) => {
      registration = null;
      throw error;
    });
    return registration;
  }
  async function activeWorker() {
    let timer;
    try {
      return await Promise.race([
        nav.serviceWorker.ready,
        new Promise((_, reject) => {
          timer = setTimeout(() => reject(new Error('The notification worker did not start. Try again.')), 10000);
        }),
      ]);
    } finally {
      clearTimeout(timer);
    }
  }
  async function save(subscription) {
    const result = await api.post('/api/push', subscription.toJSON());
    if (!result.ok) throw new Error('Could not save notifications on the server. Try again.');
  }
  async function serverKey() {
    const result = await api.get('/api/push');
    if (!result.ok || !result.data?.public_key) throw new Error('Could not prepare notifications on the server. Try again.');
    return publicKeyBytes(result.data.public_key);
  }
  function matchesKey(subscription, key) {
    const previous = subscription.options?.applicationServerKey;
    return !previous || new Uint8Array(previous).join() === key.join();
  }
  async function readSubscription(registration) {
    const registered = await registration;
    return registered.pushManager.getSubscription();
  }
  return {
    register: worker,
    async sync() {
      if (pushSupport(win, nav)) return false;
      let subscription = await readSubscription(worker());
      if (!subscription || win.Notification.permission !== 'granted') return false;
      // A host replacement can change the key for this origin. Only an
      // explicit Enable may replace a subscription bound to the old key.
      if (subscription.options?.applicationServerKey) {
        const key = await serverKey();
        // Another tab may have disabled or replaced it while the request was pending.
        subscription = await readSubscription(worker());
        if (!subscription || win.Notification.permission !== 'granted' || !matchesKey(subscription, key)) return false;
      }
      await save(subscription);
      return true;
    },
    async browserStatus() {
      const subscription = registration ? await readSubscription(registration) : null;
      return { subscribed: !!subscription, permission: win.Notification.permission };
    },
    async enable() {
      const unsupported = pushSupport(win, nav);
      if (unsupported) throw new Error(unsupported);
      const permission = await win.Notification.requestPermission();
      if (permission !== 'granted') throw new PushPermissionError();
      await worker();
      const active = await activeWorker();
      const key = await serverKey();
      let subscription = await active.pushManager.getSubscription();
      if (subscription && !matchesKey(subscription, key)) {
        await subscription.unsubscribe();
        subscription = null;
      }
      subscription ||= await active.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key });
      await save(subscription);
    },
    async disable() {
      const subscription = await readSubscription(worker());
      if (!subscription) return;
      const result = await api.post('/api/push', { endpoint: subscription.endpoint });
      if (!result.ok) throw new Error('Could not disable notifications on the server. Try again.');
      await subscription.unsubscribe();
    },
  };
}
