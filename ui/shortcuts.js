// Script injecté dans chaque page web (pas dans l'interface du navigateur).
// Il transmet les raccourcis clavier à Shadow et signale les changements d'URL
// effectués par les applications monopages (history.pushState, hash, etc.).
(function () {
  'use strict';
  if (window.top !== window) return;

  function send(msg) {
    try {
      window.ipc.postMessage(JSON.stringify(msg));
    } catch (_) {}
  }

  function reportUrl() {
    send({ type: 'url', url: location.href });
  }

  // Suivi des navigations sans rechargement (React, Vue, Angular, etc.).
  try {
    var pushState = history.pushState;
    var replaceState = history.replaceState;
    history.pushState = function () {
      var result = pushState.apply(this, arguments);
      reportUrl();
      return result;
    };
    history.replaceState = function () {
      var result = replaceState.apply(this, arguments);
      reportUrl();
      return result;
    };
    window.addEventListener('popstate', reportUrl);
    window.addEventListener('hashchange', reportUrl);
  } catch (_) {}

  document.addEventListener(
    'keydown',
    function (e) {
      var mod = e.ctrlKey || e.metaKey;
      var key = (e.key || '').toLowerCase();
      var action = null;

      if (mod && !e.shiftKey && key === 't') action = 'new_tab';
      else if (mod && !e.shiftKey && key === 'w') action = 'close_tab';
      else if (mod && !e.shiftKey && key === 'l') action = 'focus_address';
      else if (mod && !e.shiftKey && key === 'd') action = 'toggle_bookmark';
      else if (mod && !e.shiftKey && key === 'r') action = 'reload';
      else if (mod && !e.shiftKey && key === 'p') action = 'print';
      else if (mod && !e.shiftKey && key === 'h') action = 'history';
      else if (mod && e.shiftKey && key === 'i') action = 'devtools';
      else if (mod && !e.shiftKey && (key === '=' || key === '+')) action = 'zoom_in';
      else if (mod && !e.shiftKey && key === '-') action = 'zoom_out';
      else if (mod && !e.shiftKey && key === '0') action = 'zoom_reset';
      else if (mod && key === 'tab') action = e.shiftKey ? 'prev_tab' : 'next_tab';
      else if (key === 'f5') action = 'reload';
      else if (key === 'f12') action = 'devtools';
      else if (e.altKey && key === 'arrowleft') action = 'back';
      else if (e.altKey && key === 'arrowright') action = 'forward';
      else if (mod && !e.shiftKey && e.key >= '1' && e.key <= '9') {
        // Ctrl+1..8 = onglet n, Ctrl+9 = dernier onglet (comportement des navigateurs).
        action = e.key === '9' ? 'last_tab' : 'tab_' + e.key;
      }

      if (!action) return;

      e.preventDefault();
      e.stopPropagation();
      send({ type: 'shortcut', action: action });
    },
    true
  );
})();
