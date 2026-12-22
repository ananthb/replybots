// Boots the Elm app, and bridges its ports (Razorpay checkout + Meta Embedded Signup).
//
// This lives in a file rather than inline in the shell for a specific reason:
// the prerendered marketing pages (index.html, pricing.html, …) are served
// straight off Cloudflare's asset handler without invoking the Worker, so
// there is nothing to stamp a per-response CSP nonce into them. An external
// script needs no nonce, which lets every page — static or Worker-rendered —
// run under one policy with no inline script at all.
//
// That policy is strictly tighter than what it replaced: `script-src 'self'`
// admits nothing but our own files, where `'self' 'nonce-…'` also admitted
// whatever inline block carried the right nonce.
(function () {
  'use strict';

  if (!window.Elm || !window.Elm.Main) return;

  // Clear whatever the document already holds before handing <body> to Elm.
  if (document.body) document.body.replaceChildren();

  function resolveTheme() {
    if (window.matchMedia) {
      if (window.matchMedia('(prefers-color-scheme: dark)').matches) return 'dark';
      if (window.matchMedia('(prefers-color-scheme: light)').matches) return 'light';
    }
    var hour = new Date().getHours();
    return (hour >= 6 && hour < 18) ? 'light' : 'dark';
  }

  function applyTheme() {
    document.documentElement.setAttribute('data-theme', resolveTheme());
  }

  applyTheme();
  if (window.matchMedia) {
    var darkMq = window.matchMedia('(prefers-color-scheme: dark)');
    var lightMq = window.matchMedia('(prefers-color-scheme: light)');
    if (darkMq.addEventListener) {
      darkMq.addEventListener('change', applyTheme);
      lightMq.addEventListener('change', applyTheme);
    }
  }

  var reducedMotion = !!(window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches);
  var notificationPermission =
    typeof window.Notification !== 'undefined'
      ? window.Notification.permission
      : 'unsupported';

  var app = window.Elm.Main.init({
    flags: {
      width: window.innerWidth,
      reducedMotion: reducedMotion,
      notificationPermission: notificationPermission,
    },
  });

  // A signal that the app is live, for tests to wait on.
  window.__replybotsBooted = true;

  if (!app.ports) return;

  // Idempotent external script loader for on-demand SDKs (Razorpay, Facebook).
  var loadingScripts = {};
  function loadScript(src, onLoad, onError) {
    if (loadingScripts[src]) {
      loadingScripts[src].push({ onLoad: onLoad, onError: onError });
      return;
    }
    loadingScripts[src] = [{ onLoad: onLoad, onError: onError }];
    var s = document.createElement('script');
    s.src = src;
    s.async = true;
    s.onload = function () {
      var cbs = loadingScripts[src] || [];
      delete loadingScripts[src];
      cbs.forEach(function (cb) { cb.onLoad(); });
    };
    s.onerror = function () {
      var cbs = loadingScripts[src] || [];
      delete loadingScripts[src];
      cbs.forEach(function (cb) { cb.onError(); });
    };
    document.head.appendChild(s);
  }

  // Razorpay hosted checkout modal.
  if (app.ports.openCheckout && app.ports.paymentOutcome) {
    app.ports.openCheckout.subscribe(function (order) {
      function done(result) {
        app.ports.paymentOutcome.send({
          orderId: result.orderId || order.order_id || '',
          paymentId: result.paymentId || '',
          signature: result.signature || '',
          error: result.error || '',
        });
      }

      function open(Rzp) {
        try {
          new Rzp({
            key: order.key_id,
            order_id: order.order_id,
            amount: order.amount,
            currency: order.currency,
            name: 'replybots',
            handler: function (r) {
              done({
                orderId: r.razorpay_order_id,
                paymentId: r.razorpay_payment_id,
                signature: r.razorpay_signature,
              });
            },
            modal: {
              ondismiss: function () {
                done({});
              },
            },
          }).open();
        } catch (e) {
          done({ error: 'Could not open the payment window.' });
        }
      }

      if (window.Razorpay) {
        open(window.Razorpay);
        return;
      }

      loadScript(
        'https://checkout.razorpay.com/v1/checkout.js',
        function () {
          open(window.Razorpay);
        },
        function () {
          done({ error: 'Could not reach the payment provider.' });
        }
      );
    });
  }

  // Meta WhatsApp Embedded Signup JS SDK flow.
  if (app.ports.openMetaSignup && app.ports.metaSignupOutcome) {
    var activeMessageListener = null;

    app.ports.openMetaSignup.subscribe(function (opts) {
      var wabaId = '';
      var phoneNumberId = '';
      var settled = false;

      if (activeMessageListener) {
        window.removeEventListener('message', activeMessageListener);
        activeMessageListener = null;
      }

      function cleanup() {
        if (activeMessageListener) {
          window.removeEventListener('message', activeMessageListener);
          activeMessageListener = null;
        }
      }

      function finish(payload) {
        if (settled) return;
        settled = true;
        cleanup();
        app.ports.metaSignupOutcome.send(payload);
      }

      function redirectToOAuth() {
        cleanup();
        var redirectUri = window.location.origin + '/whatsapp/signup/callback';
        var url =
          'https://www.facebook.com/v21.0/dialog/oauth' +
          '?client_id=' + encodeURIComponent(opts.appId) +
          '&redirect_uri=' + encodeURIComponent(redirectUri) +
          '&response_type=code' +
          '&override_default_response_type=true' +
          (opts.configId
            ? '&config_id=' + encodeURIComponent(opts.configId)
            : '&scope=' + encodeURIComponent('whatsapp_business_management,whatsapp_business_messaging')) +
          '&state=' + encodeURIComponent(opts.state);
        window.location.assign(url);
      }

      function onMessage(event) {
        if (
          event.origin !== 'https://www.facebook.com' &&
          event.origin !== 'https://web.facebook.com'
        ) {
          return;
        }
        var data = event.data;
        if (typeof data === 'string') {
          try {
            data = JSON.parse(data);
          } catch (e) {
            return;
          }
        }
        if (!data || data.type !== 'WA_EMBEDDED_SIGNUP') return;
        if (
          (data.event === 'FINISH' ||
            data.event === 'FINISH_WHATSAPP_BUSINESS_APP_ONBOARDING' ||
            data.event === 'FINISH_ONLY_WABA') &&
          data.data
        ) {
          wabaId = data.data.waba_id || '';
          phoneNumberId = data.data.phone_number_id || '';
        }
      }

      function launch() {
        if (!window.FB) {
          redirectToOAuth();
          return;
        }

        try {
          window.FB.init({
            appId: opts.appId,
            autoLogAppEvents: true,
            xfbml: true,
            version: 'v21.0',
          });
        } catch (e) {
          redirectToOAuth();
          return;
        }

        activeMessageListener = onMessage;
        window.addEventListener('message', activeMessageListener);

        try {
          var loginOpts = {
            response_type: 'code',
            override_default_response_type: true,
            extras: {
              feature: 'whatsapp_embedded_signup',
              featureType: 'whatsapp_business_app_onboarding',
              version: 2,
              sessionInfoVersion: '3',
              setup: {},
            },
          };
          if (opts.configId) {
            loginOpts.config_id = opts.configId;
          } else {
            loginOpts.scope = 'whatsapp_business_management,whatsapp_business_messaging';
          }
          window.FB.login(
            function (response) {
              var code =
                response &&
                response.authResponse &&
                response.authResponse.code;

              if (!code) {
                finish({ status: 'cancelled' });
                return;
              }

              fetch('/whatsapp/signup/callback', {
                method: 'POST',
                credentials: 'same-origin',
                headers: {
                  'Content-Type': 'application/json',
                  'X-Replybots-Request': '1',
                  'Accept': 'application/json',
                },
                body: JSON.stringify({
                  code: code,
                  state: opts.state,
                  phone_number_id: phoneNumberId,
                  waba_id: wabaId,
                }),
              })
                .then(function (resp) {
                  if (resp.ok) {
                    finish({ status: 'ok' });
                    return null;
                  }
                  return resp
                    .json()
                    .catch(function () { return null; })
                    .then(function (body) {
                      var msg =
                        (body && body.error && body.error.message) ||
                        'Could not connect your WhatsApp Business number.';
                      finish({ status: 'error', message: msg });
                    });
                })
                .catch(function () {
                  finish({
                    status: 'error',
                    message: 'Network error while finishing WhatsApp signup.',
                  });
                });
            },
            loginOpts
          );
        } catch (e) {
          redirectToOAuth();
        }
      }

      if (window.FB) {
        launch();
        return;
      }

      loadScript(
        'https://connect.facebook.net/en_US/sdk.js',
        launch,
        function () {
          redirectToOAuth();
        }
      );
    });
  }

  // Browser notifications for incoming customer handovers.
  if (app.ports.requestNotificationPermission && app.ports.notificationPermissionChanged) {
    app.ports.requestNotificationPermission.subscribe(function () {
      if (typeof window.Notification === 'undefined') {
        app.ports.notificationPermissionChanged.send('unsupported');
        return;
      }
      try {
        var res = window.Notification.requestPermission();
        if (res && typeof res.then === 'function') {
          res
            .then(function (perm) {
              app.ports.notificationPermissionChanged.send(perm || 'default');
            })
            .catch(function () {
              app.ports.notificationPermissionChanged.send(
                window.Notification.permission || 'default'
              );
            });
        } else {
          app.ports.notificationPermissionChanged.send(
            res || window.Notification.permission || 'default'
          );
        }
      } catch (e) {
        app.ports.notificationPermissionChanged.send('denied');
      }
    });
  }

  if (app.ports.showBrowserNotification) {
    app.ports.showBrowserNotification.subscribe(function (opts) {
      if (typeof window.Notification === 'undefined') return;
      if (window.Notification.permission !== 'granted') return;
      try {
        var n = new window.Notification(opts.title, {
          body: opts.body,
          tag: opts.tag,
          icon: '/logo-192.png',
        });
        n.onclick = function () {
          window.focus();
          var target = opts.url || '/dashboard/conversations';
          if (window.location.pathname !== target) {
            window.location.assign(target);
          }
          n.close();
        };
      } catch (e) {
        if (window.console && typeof window.console.warn === 'function') {
          window.console.warn('Browser notification failed:', e);
        }
      }
    });
  }

  // Real-time per-tenant WebSocket stream (/api/events -> TenantEventsDO).
  if (app.ports.connectEvents && app.ports.incomingEvent) {
    var ws = null;
    var shouldConnect = false;
    var reconnectTimer = null;
    var backoffMs = 1000;
    var maxBackoffMs = 30000;

    function clearReconnect() {
      if (reconnectTimer !== null) {
        window.clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
    }

    function closeSocket() {
      clearReconnect();
      if (ws) {
        var old = ws;
        ws = null;
        try {
          old.onopen = null;
          old.onmessage = null;
          old.onerror = null;
          old.onclose = null;
          old.close();
        } catch (e) {
          // Ignore close errors.
        }
      }
    }

    function openSocket() {
      if (!shouldConnect || ws || typeof window.WebSocket === 'undefined') return;
      var proto = window.location.protocol === 'https:' ? 'wss://' : 'ws://';
      var url = proto + window.location.host + '/api/events';
      try {
        var sock = new window.WebSocket(url);
        ws = sock;
        sock.onopen = function () {
          backoffMs = 1000;
        };
        sock.onmessage = function (ev) {
          if (!ev || typeof ev.data !== 'string' || ev.data === 'pong') return;
          try {
            var parsed = JSON.parse(ev.data);
            if (parsed && typeof parsed === 'object') {
              app.ports.incomingEvent.send(parsed);
            }
          } catch (e) {
            // Ignore malformed event payloads.
          }
        };
        sock.onerror = function () {
          try {
            sock.close();
          } catch (e) {
            // Ignore.
          }
        };
        sock.onclose = function () {
          if (ws === sock) {
            ws = null;
          }
          if (!shouldConnect) return;
          clearReconnect();
          var delay = backoffMs;
          backoffMs = Math.min(backoffMs * 2, maxBackoffMs);
          reconnectTimer = window.setTimeout(openSocket, delay);
        };
      } catch (e) {
        ws = null;
      }
    }

    app.ports.connectEvents.subscribe(function (enable) {
      if (enable) {
        if (!shouldConnect) {
          shouldConnect = true;
          backoffMs = 1000;
        }
        openSocket();
      } else {
        shouldConnect = false;
        closeSocket();
      }
    });
  }
})();
