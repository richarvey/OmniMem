// The panel's behaviour, driven by data attributes. Templates carry no inline
// JavaScript or event handlers: memory content, feed names and skill names
// are rendered by the templates, and a page that puts such text inside a
// script is a page that can be made to run it. The Content Security Policy
// in base.html forbids inline scripts, so everything lives here.
(function () {
  var root = document.documentElement;

  function byId(id) {
    return id ? document.getElementById(id) : null;
  }

  // The page you are on, in view in a menu taller than the window.
  (function () {
    var current = document.querySelector('.sidebar .nav-link.active');
    var sidebar = current && current.closest('.sidebar');
    if (!sidebar || sidebar.scrollHeight <= sidebar.clientHeight) return;
    var foot = sidebar.querySelector('.sidebar-foot');
    var hidden = current.getBoundingClientRect().bottom -
      (sidebar.getBoundingClientRect().bottom - (foot ? foot.offsetHeight : 0));
    if (hidden > 0) sidebar.scrollTop += hidden + 12;
  })();

  // Configuration: find a setting by its label, its name or what its help
  // says. Hidden fields still belong to the form, so saving loses nothing.
  (function () {
    var find = document.querySelector('[data-settings-find]');
    if (!find) return;
    var box = find.querySelector('input');
    var said = byId('settings-found');
    var settings = Array.prototype.slice.call(document.querySelectorAll('[data-setting]'));
    var groups = Array.prototype.slice.call(document.querySelectorAll('.config-group'));
    find.hidden = false;
    function apply() {
      var words = box.value.trim().toLowerCase().split(/\s+/).filter(Boolean);
      var shown = 0;
      settings.forEach(function (setting) {
        var text = setting.textContent.toLowerCase();
        var match = words.every(function (word) { return text.indexOf(word) !== -1; });
        setting.hidden = !match;
        if (match) shown += 1;
      });
      groups.forEach(function (group) {
        group.hidden = !group.querySelector('[data-setting]:not([hidden])');
      });
      said.textContent = words.length ? (shown === 1 ? '1 setting' : shown + ' settings') : '';
    }
    box.addEventListener('input', apply);
    box.addEventListener('keydown', function (event) {
      if (event.key === 'Escape' && box.value) { box.value = ''; apply(); }
    });
  })();

  // Sidebar collapse, remembered per browser.
  (function () {
    var KEY = 'omnimem-sidebar-collapsed';
    var toggles = document.querySelectorAll('[data-sidebar-toggle]');
    function apply(collapsed) {
      root.classList.toggle('sidebar-collapsed', collapsed);
      toggles.forEach(function (btn) { btn.setAttribute('aria-expanded', String(!collapsed)); });
    }
    toggles.forEach(function (btn) {
      btn.addEventListener('click', function () {
        var collapsed = !root.classList.contains('sidebar-collapsed');
        try { localStorage.setItem(KEY, collapsed ? '1' : '0'); } catch (e) {}
        apply(collapsed);
      });
    });
    apply(root.classList.contains('sidebar-collapsed'));
  })();

  // Light or dark, remembered per browser; theme.js picked it before paint
  // and follows the system until the switch is used.
  (function () {
    var theme = window.omnimemTheme;
    var toggles = document.querySelectorAll('[data-theme-toggle]');
    if (!theme) return;
    function sync() {
      var light = theme.current() === 'light';
      toggles.forEach(function (btn) { btn.setAttribute('aria-checked', String(light)); });
    }
    toggles.forEach(function (btn) {
      btn.addEventListener('click', function () {
        theme.set(theme.current() === 'light' ? 'dark' : 'light');
        sync();
      });
    });
    theme.watch(sync);
    sync();
  })();

  // The sidebar scrolls on a short window: the current page's item is
  // always in view.
  var current = document.querySelector('.sidebar [aria-current="page"]');
  var narrow = window.matchMedia && window.matchMedia('(max-width: 768px)').matches;
  if (current && current.scrollIntoView && !narrow) current.scrollIntoView({ block: 'nearest' });

  // The menu is a <details>, open in the markup so it works without
  // scripts. On a phone it folds behind its Menu toggle until asked for.
  (function () {
    var menu = document.querySelector('[data-nav-menu]');
    if (!menu || !window.matchMedia) return;
    var phone = window.matchMedia('(max-width: 768px)');
    function fit() { menu.open = !phone.matches; }
    fit();
    if (phone.addEventListener) phone.addEventListener('change', fit);
  })();

  // Clicks: dismiss a flash, open or close a modal, proxy a click to a
  // hidden file input, add a skill row, or fill the domains field from a
  // suggestion. Delegated, so rows htmx swaps in later work too.
  document.addEventListener('click', function (event) {
    var el = event.target.closest('[data-dismiss], [data-show], [data-hide], [data-click-target], [data-add-skill-row], [data-fill-domains]');
    if (!el) return;
    if (el.hasAttribute('data-dismiss')) {
      el.parentElement.remove();
      return;
    }
    if (el.hasAttribute('data-click-target')) {
      var target = byId(el.getAttribute('data-click-target'));
      if (target) target.click();
      return;
    }
    if (el.hasAttribute('data-show')) {
      var shown = byId(el.getAttribute('data-show'));
      // A <dialog> opens as a modal: focus moves in, Escape closes it.
      if (shown && shown.showModal) shown.showModal();
      else if (shown) shown.style.display = 'flex';
      return;
    }
    if (el.hasAttribute('data-hide')) {
      var hidden = byId(el.getAttribute('data-hide'));
      if (hidden && hidden.close) hidden.close();
      else if (hidden) hidden.style.display = 'none';
      var cleared = byId(el.getAttribute('data-clear'));
      if (cleared) cleared.innerHTML = '';
      return;
    }
    if (el.hasAttribute('data-add-skill-row')) {
      var rows = byId('skill-rows');
      if (!rows || !rows.lastElementChild) return;
      var row = rows.lastElementChild.cloneNode(true);
      var domain = row.querySelector('input[name="skill_domain"]');
      var influence = row.querySelector('input[name="skill_influence"]');
      if (domain) domain.value = '';
      if (influence) influence.value = '5';
      rows.appendChild(row);
      return;
    }
    if (el.hasAttribute('data-fill-domains')) {
      var field = byId(el.getAttribute('data-fill-domains'));
      if (field) field.value = el.getAttribute('data-domains') || '';
      var suggestion = el.closest('.domain-suggestion');
      if (suggestion) suggestion.remove();
    }
  });

  // A dialog closed any way (Escape included) forgets its last result.
  document.querySelectorAll('dialog[data-dialog]').forEach(function (dialog) {
    dialog.addEventListener('close', function () {
      var cleared = byId(dialog.getAttribute('data-clear'));
      if (cleared) cleared.innerHTML = '';
    });
  });

  // An open row menu closes on Escape, or on a click anywhere else.
  function closeRowMenus(except) {
    document.querySelectorAll('details.row-menu[open]').forEach(function (menu) {
      if (menu === except) return;
      var hadFocus = menu.contains(document.activeElement);
      menu.removeAttribute('open');
      var summary = menu.querySelector('summary');
      if (hadFocus && summary) summary.focus();
    });
  }
  document.addEventListener('click', function (event) {
    closeRowMenus(event.target.closest('details.row-menu'));
  });
  document.addEventListener('keydown', function (event) {
    if (event.key === 'Escape') closeRowMenus(null);
  });

  // A file input that submits its form as soon as a file is chosen, and a
  // filter form whose selects apply as soon as they change.
  document.addEventListener('change', function (event) {
    var input = event.target.closest('[data-submit-on-change]');
    if (input && input.form) { input.form.submit(); return; }
    var select = event.target.closest('select');
    var auto = select && select.form && select.form.hasAttribute('data-auto-submit');
    if (auto) select.form.submit();
  });

  // Destructive forms ask first. The question is plain text in an
  // attribute, so a name inside it is only ever text.

  // Copy a piece of text the page shows (the lines to give an agent).
  document.addEventListener('click', function (event) {
    var button = event.target.closest('[data-copy-target]');
    var source = button && byId(button.getAttribute('data-copy-target'));
    if (!source || !navigator.clipboard) return;
    navigator.clipboard.writeText(source.textContent.trim()).then(function () {
      var label = button.textContent;
      button.textContent = 'Copied';
      setTimeout(function () { button.textContent = label; }, 1500);
    });
  });
  document.addEventListener('submit', function (event) {
    var form = event.target.closest('[data-confirm]');
    if (form && !window.confirm(form.getAttribute('data-confirm'))) {
      event.preventDefault();
      return;
    }
    // A slow GET (a duplicate scan) says it is working and can't be sent twice.
    var busy = event.target.closest('[data-busy-on-submit]');
    if (busy) {
      var note = busy.querySelector('.busy-note');
      if (note) note.textContent = 'Scanning…';
      busy.querySelectorAll('button[type="submit"]').forEach(function (b) { b.disabled = true; });
    }
  });

  // A duplicate cluster left with one member after an in-place archive is
  // settled: say so instead of showing a cluster of one.
  document.addEventListener('htmx:afterSwap', function (event) {
    var cluster = event.target.closest ? event.target.closest('.cluster') : null;
    document.querySelectorAll('.cluster').forEach(function (c) {
      if (c.querySelectorAll('.cluster-row').length < 2) {
        c.classList.add('cluster-settled');
        c.innerHTML = '<p class="cluster-head" role="status">Settled: one copy left.</p>';
      }
    });
    if (cluster) cluster = null;
  });

  // htmx doesn't swap an error response, so a refused action would look
  // like nothing happened: say so in the flash area instead.
  document.addEventListener('htmx:responseError', function (event) {
    var area = byId('flash-area');
    if (!area) return;
    var note = document.createElement('div');
    note.className = 'flash flash-error';
    note.setAttribute('role', 'alert');
    var status = event.detail && event.detail.xhr ? event.detail.xhr.status : 0;
    note.textContent = status === 409
      ? 'That could not be done: it may have changed since the page loaded. Reload and try again.'
      : 'Something went wrong (' + status + '). Reload and try again.';
    var close = document.createElement('button');
    close.className = 'flash-close';
    close.setAttribute('data-dismiss', '');
    close.setAttribute('aria-label', 'Dismiss');
    close.textContent = '\u00d7';
    note.appendChild(close);
    area.appendChild(note);
    note.scrollIntoView({ block: 'nearest' });
  });

  // The starting page polls until the services are up.
  var reload = document.querySelector('[data-reload-after]');
  if (reload) {
    var delay = parseInt(reload.getAttribute('data-reload-after'), 10) || 2000;
    setTimeout(function () { location.reload(); }, delay);
  }
})();
