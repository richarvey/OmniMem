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

  // Icons for the menu, from Font Awesome Free 6.7.2 (CC BY 4.0,
  // https://fontawesome.com/license/free). They show in the green rail the
  // sidebar folds to, where the words are hidden.
  var ICONS = {
    'angles-left': ['0 0 512 512', 'M41.4 233.4c-12.5 12.5-12.5 32.8 0 45.3l160 160c12.5 12.5 32.8 12.5 45.3 0s12.5-32.8 0-45.3L109.3 256 246.6 118.6c12.5-12.5 12.5-32.8 0-45.3s-32.8-12.5-45.3 0l-160 160zm352-160l-160 160c-12.5 12.5-12.5 32.8 0 45.3l160 160c12.5 12.5 32.8 12.5 45.3 0s12.5-32.8 0-45.3L301.3 256 438.6 118.6c12.5-12.5 12.5-32.8 0-45.3s-32.8-12.5-45.3 0z'],
    'angles-right': ['0 0 512 512', 'M470.6 278.6c12.5-12.5 12.5-32.8 0-45.3l-160-160c-12.5-12.5-32.8-12.5-45.3 0s-12.5 32.8 0 45.3L402.7 256 265.4 393.4c-12.5 12.5-12.5 32.8 0 45.3s32.8 12.5 45.3 0l160-160zm-352 160l160-160c12.5-12.5 12.5-32.8 0-45.3l-160-160c-12.5-12.5-32.8-12.5-45.3 0s-12.5 32.8 0 45.3L210.7 256 73.4 393.4c-12.5 12.5-12.5 32.8 0 45.3s32.8 12.5 45.3 0z'],
    'box-archive': ['0 0 512 512', 'M32 32l448 0c17.7 0 32 14.3 32 32l0 32c0 17.7-14.3 32-32 32L32 128C14.3 128 0 113.7 0 96L0 64C0 46.3 14.3 32 32 32zm0 128l448 0 0 256c0 35.3-28.7 64-64 64L96 480c-35.3 0-64-28.7-64-64l0-256zm128 80c0 8.8 7.2 16 16 16l160 0c8.8 0 16-7.2 16-16s-7.2-16-16-16l-160 0c-8.8 0-16 7.2-16 16z'],
    'brain': ['0 0 512 512', 'M184 0c30.9 0 56 25.1 56 56l0 400c0 30.9-25.1 56-56 56c-28.9 0-52.7-21.9-55.7-50.1c-5.2 1.4-10.7 2.1-16.3 2.1c-35.3 0-64-28.7-64-64c0-7.4 1.3-14.6 3.6-21.2C21.4 367.4 0 338.2 0 304c0-31.9 18.7-59.5 45.8-72.3C37.1 220.8 32 207 32 192c0-30.7 21.6-56.3 50.4-62.6C80.8 123.9 80 118 80 112c0-29.9 20.6-55.1 48.3-62.1C131.3 21.9 155.1 0 184 0zM328 0c28.9 0 52.6 21.9 55.7 49.9c27.8 7 48.3 32.1 48.3 62.1c0 6-.8 11.9-2.4 17.4c28.8 6.2 50.4 31.9 50.4 62.6c0 15-5.1 28.8-13.8 39.7C493.3 244.5 512 272.1 512 304c0 34.2-21.4 63.4-51.6 74.8c2.3 6.6 3.6 13.8 3.6 21.2c0 35.3-28.7 64-64 64c-5.6 0-11.1-.7-16.3-2.1c-3 28.2-26.8 50.1-55.7 50.1c-30.9 0-56-25.1-56-56l0-400c0-30.9 25.1-56 56-56z'],
    'chart-line': ['0 0 512 512', 'M64 64c0-17.7-14.3-32-32-32S0 46.3 0 64L0 400c0 44.2 35.8 80 80 80l400 0c17.7 0 32-14.3 32-32s-14.3-32-32-32L80 416c-8.8 0-16-7.2-16-16L64 64zm406.6 86.6c12.5-12.5 12.5-32.8 0-45.3s-32.8-12.5-45.3 0L320 210.7l-57.4-57.4c-12.5-12.5-32.8-12.5-45.3 0l-112 112c-12.5 12.5-12.5 32.8 0 45.3s32.8 12.5 45.3 0L240 221.3l57.4 57.4c12.5 12.5 32.8 12.5 45.3 0l128-128z'],
    'circle-question': ['0 0 512 512', 'M256 512A256 256 0 1 0 256 0a256 256 0 1 0 0 512zM169.8 165.3c7.9-22.3 29.1-37.3 52.8-37.3l58.3 0c34.9 0 63.1 28.3 63.1 63.1c0 22.6-12.1 43.5-31.7 54.8L280 264.4c-.2 13-10.9 23.6-24 23.6c-13.3 0-24-10.7-24-24l0-13.5c0-8.6 4.6-16.5 12.1-20.8l44.3-25.4c4.7-2.7 7.6-7.7 7.6-13.1c0-8.4-6.8-15.1-15.1-15.1l-58.3 0c-3.4 0-6.4 2.1-7.5 5.3l-.4 1.2c-4.4 12.5-18.2 19-30.6 14.6s-19-18.2-14.6-30.6l.4-1.2zM224 352a32 32 0 1 1 64 0 32 32 0 1 1 -64 0z'],
    'clone': ['0 0 512 512', 'M288 448L64 448l0-224 64 0 0-64-64 0c-35.3 0-64 28.7-64 64L0 448c0 35.3 28.7 64 64 64l224 0c35.3 0 64-28.7 64-64l0-64-64 0 0 64zm-64-96l224 0c35.3 0 64-28.7 64-64l0-224c0-35.3-28.7-64-64-64L224 0c-35.3 0-64 28.7-64 64l0 224c0 35.3 28.7 64 64 64z'],
    'cloud': ['0 0 640 512', 'M0 336c0 79.5 64.5 144 144 144l368 0c70.7 0 128-57.3 128-128c0-61.9-44-113.6-102.4-125.4c4.1-10.7 6.4-22.4 6.4-34.6c0-53-43-96-96-96c-19.7 0-38.1 6-53.3 16.2C367 64.2 315.3 32 256 32C167.6 32 96 103.6 96 192c0 2.7 .1 5.4 .2 8.1C40.2 219.8 0 273.2 0 336z'],
    'cloud-arrow-up': ['0 0 640 512', 'M144 480C64.5 480 0 415.5 0 336c0-62.8 40.2-116.2 96.2-135.9c-.1-2.7-.2-5.4-.2-8.1c0-88.4 71.6-160 160-160c59.3 0 111 32.2 138.7 80.2C409.9 102 428.3 96 448 96c53 0 96 43 96 96c0 12.2-2.3 23.8-6.4 34.6C596 238.4 640 290.1 640 352c0 70.7-57.3 128-128 128l-368 0zm79-217c-9.4 9.4-9.4 24.6 0 33.9s24.6 9.4 33.9 0l39-39L296 392c0 13.3 10.7 24 24 24s24-10.7 24-24l0-134.1 39 39c9.4 9.4 24.6 9.4 33.9 0s9.4-24.6 0-33.9l-80-80c-9.4-9.4-24.6-9.4-33.9 0l-80 80z'],
    'cloud-moon': ['0 0 640 512', 'M495.8 0c5.5 0 10.9 .2 16.3 .7c7 .6 12.8 5.7 14.3 12.5s-1.6 13.9-7.7 17.3c-44.4 25.2-74.4 73-74.4 127.8c0 81 65.5 146.6 146.2 146.6c8.6 0 17-.7 25.1-2.1c6.9-1.2 13.8 2.2 17 8.5s1.9 13.8-3.1 18.7c-34.5 33.6-81.7 54.4-133.6 54.4c-9.3 0-18.4-.7-27.4-1.9c-11.2-22.6-29.8-40.9-52.6-51.7c-2.7-58.5-50.3-105.3-109.2-106.7c-1.7-10.4-2.6-21-2.6-31.8C304 86.1 389.8 0 495.8 0zM447.9 431.9c0 44.2-35.8 80-80 80L96 511.9c-53 0-96-43-96-96c0-47.6 34.6-87 80-94.6l0-1.3c0-53 43-96 96-96c34.9 0 65.4 18.6 82.2 46.4c13-9.1 28.8-14.4 45.8-14.4c44.2 0 80 35.8 80 80c0 5.9-.6 11.7-1.9 17.2c37.4 6.7 65.8 39.4 65.8 78.7z'],
    'eye-slash': ['0 0 640 512', 'M38.8 5.1C28.4-3.1 13.3-1.2 5.1 9.2S-1.2 34.7 9.2 42.9l592 464c10.4 8.2 25.5 6.3 33.7-4.1s6.3-25.5-4.1-33.7L525.6 386.7c39.6-40.6 66.4-86.1 79.9-118.4c3.3-7.9 3.3-16.7 0-24.6c-14.9-35.7-46.2-87.7-93-131.1C465.5 68.8 400.8 32 320 32c-68.2 0-125 26.3-169.3 60.8L38.8 5.1zM223.1 149.5C248.6 126.2 282.7 112 320 112c79.5 0 144 64.5 144 144c0 24.9-6.3 48.3-17.4 68.7L408 294.5c8.4-19.3 10.6-41.4 4.8-63.3c-11.1-41.5-47.8-69.4-88.6-71.1c-5.8-.2-9.2 6.1-7.4 11.7c2.1 6.4 3.3 13.2 3.3 20.3c0 10.2-2.4 19.8-6.6 28.3l-90.3-70.8zM373 389.9c-16.4 6.5-34.3 10.1-53 10.1c-79.5 0-144-64.5-144-144c0-6.9 .5-13.6 1.4-20.2L83.1 161.5C60.3 191.2 44 220.8 34.5 243.7c-3.3 7.9-3.3 16.7 0 24.6c14.9 35.7 46.2 87.7 93 131.1C174.5 443.2 239.2 480 320 480c47.8 0 89.9-12.9 126.2-32.5L373 389.9z'],
    'folder-open': ['0 0 576 512', 'M88.7 223.8L0 375.8 0 96C0 60.7 28.7 32 64 32l117.5 0c17 0 33.3 6.7 45.3 18.7l26.5 26.5c12 12 28.3 18.7 45.3 18.7L416 96c35.3 0 64 28.7 64 64l0 32-336 0c-22.8 0-43.8 12.1-55.3 31.8zm27.6 16.1C122.1 230 132.6 224 144 224l400 0c11.5 0 22 6.1 27.7 16.1s5.7 22.2-.1 32.1l-112 192C453.9 474 443.4 480 432 480L32 480c-11.5 0-22-6.1-27.7-16.1s-5.7-22.2 .1-32.1l112-192z'],
    'gauge-high': ['0 0 512 512', 'M0 256a256 256 0 1 1 512 0A256 256 0 1 1 0 256zM288 96a32 32 0 1 0 -64 0 32 32 0 1 0 64 0zM256 416c35.3 0 64-28.7 64-64c0-17.4-6.9-33.1-18.1-44.6L366 161.7c5.3-12.1-.2-26.3-12.3-31.6s-26.3 .2-31.6 12.3L257.9 288c-.6 0-1.3 0-1.9 0c-35.3 0-64 28.7-64 64s28.7 64 64 64zM176 144a32 32 0 1 0 -64 0 32 32 0 1 0 64 0zM96 288a32 32 0 1 0 0-64 32 32 0 1 0 0 64zm352-32a32 32 0 1 0 -64 0 32 32 0 1 0 64 0z'],
    'gear': ['0 0 512 512', 'M495.9 166.6c3.2 8.7 .5 18.4-6.4 24.6l-43.3 39.4c1.1 8.3 1.7 16.8 1.7 25.4s-.6 17.1-1.7 25.4l43.3 39.4c6.9 6.2 9.6 15.9 6.4 24.6c-4.4 11.9-9.7 23.3-15.8 34.3l-4.7 8.1c-6.6 11-14 21.4-22.1 31.2c-5.9 7.2-15.7 9.6-24.5 6.8l-55.7-17.7c-13.4 10.3-28.2 18.9-44 25.4l-12.5 57.1c-2 9.1-9 16.3-18.2 17.8c-13.8 2.3-28 3.5-42.5 3.5s-28.7-1.2-42.5-3.5c-9.2-1.5-16.2-8.7-18.2-17.8l-12.5-57.1c-15.8-6.5-30.6-15.1-44-25.4L83.1 425.9c-8.8 2.8-18.6 .3-24.5-6.8c-8.1-9.8-15.5-20.2-22.1-31.2l-4.7-8.1c-6.1-11-11.4-22.4-15.8-34.3c-3.2-8.7-.5-18.4 6.4-24.6l43.3-39.4C64.6 273.1 64 264.6 64 256s.6-17.1 1.7-25.4L22.4 191.2c-6.9-6.2-9.6-15.9-6.4-24.6c4.4-11.9 9.7-23.3 15.8-34.3l4.7-8.1c6.6-11 14-21.4 22.1-31.2c5.9-7.2 15.7-9.6 24.5-6.8l55.7 17.7c13.4-10.3 28.2-18.9 44-25.4l12.5-57.1c2-9.1 9-16.3 18.2-17.8C227.3 1.2 241.5 0 256 0s28.7 1.2 42.5 3.5c9.2 1.5 16.2 8.7 18.2 17.8l12.5 57.1c15.8 6.5 30.6 15.1 44 25.4l55.7-17.7c8.8-2.8 18.6-.3 24.5 6.8c8.1 9.8 15.5 20.2 22.1 31.2l4.7 8.1c6.1 11 11.4 22.4 15.8 34.3zM256 336a80 80 0 1 0 0-160 80 80 0 1 0 0 160z'],
    'globe': ['0 0 512 512', 'M352 256c0 22.2-1.2 43.6-3.3 64l-185.3 0c-2.2-20.4-3.3-41.8-3.3-64s1.2-43.6 3.3-64l185.3 0c2.2 20.4 3.3 41.8 3.3 64zm28.8-64l123.1 0c5.3 20.5 8.1 41.9 8.1 64s-2.8 43.5-8.1 64l-123.1 0c2.1-20.6 3.2-42 3.2-64s-1.1-43.4-3.2-64zm112.6-32l-116.7 0c-10-63.9-29.8-117.4-55.3-151.6c78.3 20.7 142 77.5 171.9 151.6zm-149.1 0l-176.6 0c6.1-36.4 15.5-68.6 27-94.7c10.5-23.6 22.2-40.7 33.5-51.5C239.4 3.2 248.7 0 256 0s16.6 3.2 27.8 13.8c11.3 10.8 23 27.9 33.5 51.5c11.6 26 20.9 58.2 27 94.7zm-209 0L18.6 160C48.6 85.9 112.2 29.1 190.6 8.4C165.1 42.6 145.3 96.1 135.3 160zM8.1 192l123.1 0c-2.1 20.6-3.2 42-3.2 64s1.1 43.4 3.2 64L8.1 320C2.8 299.5 0 278.1 0 256s2.8-43.5 8.1-64zM194.7 446.6c-11.6-26-20.9-58.2-27-94.6l176.6 0c-6.1 36.4-15.5 68.6-27 94.6c-10.5 23.6-22.2 40.7-33.5 51.5C272.6 508.8 263.3 512 256 512s-16.6-3.2-27.8-13.8c-11.3-10.8-23-27.9-33.5-51.5zM135.3 352c10 63.9 29.8 117.4 55.3 151.6C112.2 482.9 48.6 426.1 18.6 352l116.7 0zm358.1 0c-30 74.1-93.6 130.9-171.9 151.6c25.5-34.2 45.2-87.7 55.3-151.6l116.7 0z'],
    'graduation-cap': ['0 0 640 512', 'M320 32c-8.1 0-16.1 1.4-23.7 4.1L15.8 137.4C6.3 140.9 0 149.9 0 160s6.3 19.1 15.8 22.6l57.9 20.9C57.3 229.3 48 259.8 48 291.9l0 28.1c0 28.4-10.8 57.7-22.3 80.8c-6.5 13-13.9 25.8-22.5 37.6C0 442.7-.9 448.3 .9 453.4s6 8.9 11.2 10.2l64 16c4.2 1.1 8.7 .3 12.4-2s6.3-6.1 7.1-10.4c8.6-42.8 4.3-81.2-2.1-108.7C90.3 344.3 86 329.8 80 316.5l0-24.6c0-30.2 10.2-58.7 27.9-81.5c12.9-15.5 29.6-28 49.2-35.7l157-61.7c8.2-3.2 17.5 .8 20.7 9s-.8 17.5-9 20.7l-157 61.7c-12.4 4.9-23.3 12.4-32.2 21.6l159.6 57.6c7.6 2.7 15.6 4.1 23.7 4.1s16.1-1.4 23.7-4.1L624.2 182.6c9.5-3.4 15.8-12.5 15.8-22.6s-6.3-19.1-15.8-22.6L343.7 36.1C336.1 33.4 328.1 32 320 32zM128 408c0 35.3 86 72 192 72s192-36.7 192-72L496.7 262.6 354.5 314c-11.1 4-22.8 6-34.5 6s-23.5-2-34.5-6L143.3 262.6 128 408z'],
    'lightbulb': ['0 0 384 512', 'M272 384c9.6-31.9 29.5-59.1 49.2-86.2c0 0 0 0 0 0c5.2-7.1 10.4-14.2 15.4-21.4c19.8-28.5 31.4-63 31.4-100.3C368 78.8 289.2 0 192 0S16 78.8 16 176c0 37.3 11.6 71.9 31.4 100.3c5 7.2 10.2 14.3 15.4 21.4c0 0 0 0 0 0c19.8 27.1 39.7 54.4 49.2 86.2l160 0zM192 512c44.2 0 80-35.8 80-80l0-16-160 0 0 16c0 44.2 35.8 80 80 80zM112 176c0 8.8-7.2 16-16 16s-16-7.2-16-16c0-61.9 50.1-112 112-112c8.8 0 16 7.2 16 16s-7.2 16-16 16c-44.2 0-80 35.8-80 80z'],
    'list-check': ['0 0 512 512', 'M152.1 38.2c9.9 8.9 10.7 24 1.8 33.9l-72 80c-4.4 4.9-10.6 7.8-17.2 7.9s-12.9-2.4-17.6-7L7 113C-2.3 103.6-2.3 88.4 7 79s24.6-9.4 33.9 0l22.1 22.1 55.1-61.2c8.9-9.9 24-10.7 33.9-1.8zm0 160c9.9 8.9 10.7 24 1.8 33.9l-72 80c-4.4 4.9-10.6 7.8-17.2 7.9s-12.9-2.4-17.6-7L7 273c-9.4-9.4-9.4-24.6 0-33.9s24.6-9.4 33.9 0l22.1 22.1 55.1-61.2c8.9-9.9 24-10.7 33.9-1.8zM224 96c0-17.7 14.3-32 32-32l224 0c17.7 0 32 14.3 32 32s-14.3 32-32 32l-224 0c-17.7 0-32-14.3-32-32zm0 160c0-17.7 14.3-32 32-32l224 0c17.7 0 32 14.3 32 32s-14.3 32-32 32l-224 0c-17.7 0-32-14.3-32-32zM160 416c0-17.7 14.3-32 32-32l288 0c17.7 0 32 14.3 32 32s-14.3 32-32 32l-288 0c-17.7 0-32-14.3-32-32zM48 368a48 48 0 1 1 0 96 48 48 0 1 1 0-96z'],
    'magnifying-glass': ['0 0 512 512', 'M416 208c0 45.9-14.9 88.3-40 122.7L502.6 457.4c12.5 12.5 12.5 32.8 0 45.3s-32.8 12.5-45.3 0L330.7 376c-34.4 25.2-76.8 40-122.7 40C93.1 416 0 322.9 0 208S93.1 0 208 0S416 93.1 416 208zM208 352a144 144 0 1 0 0-288 144 144 0 1 0 0 288z'],
    // Drawn for OmniMem rather than taken from Font Awesome, whose newspaper
    // reads as a phone at this size: a page with a headline and two columns.
    'newspaper': ['0 0 512 512', 'M64 48h384c17.7 0 32 14.3 32 32v352c0 17.7-14.3 32-32 32H64c-17.7 0-32-14.3-32-32V80c0-17.7 14.3-32 32-32zm24 56v304h336V104H88zm40 40h256v64H128v-64zm0 104h112v32H128v-32zm144 0h112v32H272v-32zm-144 64h112v32H128v-32zm144 0h112v32H272v-32z'],
    'plus': ['0 0 448 512', 'M256 80c0-17.7-14.3-32-32-32s-32 14.3-32 32l0 144L48 224c-17.7 0-32 14.3-32 32s14.3 32 32 32l144 0 0 144c0 17.7 14.3 32 32 32s32-14.3 32-32l0-144 144 0c17.7 0 32-14.3 32-32s-14.3-32-32-32l-144 0 0-144z'],
    'road-barrier': ['0 0 640 512', 'M32 32C14.3 32 0 46.3 0 64L0 448c0 17.7 14.3 32 32 32s32-14.3 32-32l0-181.7L149.2 96 64 96l0-32c0-17.7-14.3-32-32-32zM405.2 96l-74.3 0-5.4 10.7L234.8 288l74.3 0 5.4-10.7L405.2 96zM362.8 288l74.3 0 5.4-10.7L533.2 96l-74.3 0-5.4 10.7L362.8 288zM202.8 96l-5.4 10.7L106.8 288l74.3 0 5.4-10.7L277.2 96l-74.3 0zm288 192l85.2 0 0 160c0 17.7 14.3 32 32 32s32-14.3 32-32l0-384c0-17.7-14.3-32-32-32s-32 14.3-32 32l0 53.7L490.8 288z'],
    'route': ['0 0 512 512', 'M512 96c0 50.2-59.1 125.1-84.6 155c-3.8 4.4-9.4 6.1-14.5 5L320 256c-17.7 0-32 14.3-32 32s14.3 32 32 32l96 0c53 0 96 43 96 96s-43 96-96 96l-276.4 0c8.7-9.9 19.3-22.6 30-36.8c6.3-8.4 12.8-17.6 19-27.2L416 448c17.7 0 32-14.3 32-32s-14.3-32-32-32l-96 0c-53 0-96-43-96-96s43-96 96-96l39.8 0c-21-31.5-39.8-67.7-39.8-96c0-53 43-96 96-96s96 43 96 96zM117.1 489.1c-3.8 4.3-7.2 8.1-10.1 11.3l-1.8 2-.2-.2c-6 4.6-14.6 4-20-1.8C59.8 473 0 402.5 0 352c0-53 43-96 96-96s96 43 96 96c0 30-21.1 67-43.5 97.9c-10.7 14.7-21.7 28-30.8 38.5l-.6 .7zM128 352a32 32 0 1 0 -64 0 32 32 0 1 0 64 0zM416 128a32 32 0 1 0 0-64 32 32 0 1 0 0 64z'],
    'rss': ['0 0 448 512', 'M0 64C0 46.3 14.3 32 32 32c229.8 0 416 186.2 416 416c0 17.7-14.3 32-32 32s-32-14.3-32-32C384 253.6 226.4 96 32 96C14.3 96 0 81.7 0 64zM0 416a64 64 0 1 1 128 0A64 64 0 1 1 0 416zM32 160c159.1 0 288 128.9 288 288c0 17.7-14.3 32-32 32s-32-14.3-32-32c0-123.7-100.3-224-224-224c-17.7 0-32-14.3-32-32s14.3-32 32-32z'],
    'scale-balanced': ['0 0 640 512', 'M384 32l128 0c17.7 0 32 14.3 32 32s-14.3 32-32 32L398.4 96c-5.2 25.8-22.9 47.1-46.4 57.3L352 448l160 0c17.7 0 32 14.3 32 32s-14.3 32-32 32l-192 0-192 0c-17.7 0-32-14.3-32-32s14.3-32 32-32l160 0 0-294.7c-23.5-10.3-41.2-31.6-46.4-57.3L128 96c-17.7 0-32-14.3-32-32s14.3-32 32-32l128 0c14.6-19.4 37.8-32 64-32s49.4 12.6 64 32zm55.6 288l144.9 0L512 195.8 439.6 320zM512 416c-62.9 0-115.2-34-126-78.9c-2.6-11 1-22.3 6.7-32.1l95.2-163.2c5-8.6 14.2-13.8 24.1-13.8s19.1 5.3 24.1 13.8l95.2 163.2c5.7 9.8 9.3 21.1 6.7 32.1C627.2 382 574.9 416 512 416zM126.8 195.8L54.4 320l144.9 0L126.8 195.8zM.9 337.1c-2.6-11 1-22.3 6.7-32.1l95.2-163.2c5-8.6 14.2-13.8 24.1-13.8s19.1 5.3 24.1 13.8l95.2 163.2c5.7 9.8 9.3 21.1 6.7 32.1C242 382 189.7 416 126.8 416S11.7 382 .9 337.1z'],
    'sliders': ['0 0 512 512', 'M0 416c0 17.7 14.3 32 32 32l54.7 0c12.3 28.3 40.5 48 73.3 48s61-19.7 73.3-48L480 448c17.7 0 32-14.3 32-32s-14.3-32-32-32l-246.7 0c-12.3-28.3-40.5-48-73.3-48s-61 19.7-73.3 48L32 384c-17.7 0-32 14.3-32 32zm128 0a32 32 0 1 1 64 0 32 32 0 1 1 -64 0zM320 256a32 32 0 1 1 64 0 32 32 0 1 1 -64 0zm32-80c-32.8 0-61 19.7-73.3 48L32 224c-17.7 0-32 14.3-32 32s14.3 32 32 32l246.7 0c12.3 28.3 40.5 48 73.3 48s61-19.7 73.3-48l54.7 0c17.7 0 32-14.3 32-32s-14.3-32-32-32l-54.7 0c-12.3-28.3-40.5-48-73.3-48zM192 128a32 32 0 1 1 0-64 32 32 0 1 1 0 64zm73.3-64C253 35.7 224.8 16 192 16s-61 19.7-73.3 48L32 64C14.3 64 0 78.3 0 96s14.3 32 32 32l86.7 0c12.3 28.3 40.5 48 73.3 48s61-19.7 73.3-48L480 128c17.7 0 32-14.3 32-32s-14.3-32-32-32L265.3 64z'],
    'tower-broadcast': ['0 0 576 512', 'M80.3 44C69.8 69.9 64 98.2 64 128s5.8 58.1 16.3 84c6.6 16.4-1.3 35-17.7 41.7s-35-1.3-41.7-17.7C7.4 202.6 0 166.1 0 128S7.4 53.4 20.9 20C27.6 3.6 46.2-4.3 62.6 2.3S86.9 27.6 80.3 44zM555.1 20C568.6 53.4 576 89.9 576 128s-7.4 74.6-20.9 108c-6.6 16.4-25.3 24.3-41.7 17.7S489.1 228.4 495.7 212c10.5-25.9 16.3-54.2 16.3-84s-5.8-58.1-16.3-84C489.1 27.6 497 9 513.4 2.3s35 1.3 41.7 17.7zM352 128c0 23.7-12.9 44.4-32 55.4L320 480c0 17.7-14.3 32-32 32s-32-14.3-32-32l0-296.6c-19.1-11.1-32-31.7-32-55.4c0-35.3 28.7-64 64-64s64 28.7 64 64zM170.6 76.8C163.8 92.4 160 109.7 160 128s3.8 35.6 10.6 51.2c7.1 16.2-.3 35.1-16.5 42.1s-35.1-.3-42.1-16.5c-10.3-23.6-16-49.6-16-76.8s5.7-53.2 16-76.8c7.1-16.2 25.9-23.6 42.1-16.5s23.6 25.9 16.5 42.1zM464 51.2c10.3 23.6 16 49.6 16 76.8s-5.7 53.2-16 76.8c-7.1 16.2-25.9 23.6-42.1 16.5s-23.6-25.9-16.5-42.1c6.8-15.6 10.6-32.9 10.6-51.2s-3.8-35.6-10.6-51.2c-7.1-16.2 .3-35.1 16.5-42.1s35.1 .3 42.1 16.5z'],
  };
  // Which icon each menu link gets, by its path under the panel's root.
  var BY_PATH = {
    '/': 'gauge-high',
    '/search': 'magnifying-glass',
    '/unconfirmed': 'circle-question',
    '/contradictions': 'scale-balanced',
    '/duplicates': 'clone',
    '/memories': 'brain',
    '/memories?namespace=preference': 'sliders',
    '/projects': 'folder-open',
    '/skills': 'graduation-cap',
    '/daydream': 'cloud-moon',
    '/experience': 'route',
    '/experience/graveyard': 'road-barrier',
    '/memories?namespace=knowledge&source=rss': 'newspaper',
    '/memories?namespace=knowledge&source=learned': 'lightbulb',
    '/feeds': 'rss',
    '/cloud/backups': 'cloud-arrow-up',
    '/cloud/telepathy': 'tower-broadcast',
    '/tunnel': 'globe',
    '/suppressions': 'eye-slash',
    '/audit': 'list-check',
    '/telemetry': 'chart-line',
    '/backups': 'box-archive',
    '/configuration': 'gear',
    '/create': 'plus',
  };
  function svg(name, cls) {
    var icon = ICONS[name];
    var made = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    made.setAttribute('viewBox', icon[0]);
    made.setAttribute('aria-hidden', 'true');
    made.setAttribute('focusable', 'false');
    made.setAttribute('class', cls);
    var path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    path.setAttribute('d', icon[1]);
    made.appendChild(path);
    return made;
  }
  (function () {
    var logo = document.querySelector('.sidebar .logo a');
    var base = logo ? logo.getAttribute('href').replace(/\/$/, '') : '';
    document.querySelectorAll('.sidebar .nav-link, .sidebar .nav-create').forEach(function (link) {
      var href = link.getAttribute('href') || '';
      var name = link.target === '_blank' ? 'cloud' : BY_PATH[href.indexOf(base) === 0 ? href.slice(base.length) || '/' : href];
      if (!name || !ICONS[name]) return;
      link.insertBefore(svg(name, 'nav-icon'), link.firstChild);
      // A name to show beside the icon in the rail (see the tooltip below).
      var label = link.querySelector('.nav-label');
      link.setAttribute('data-tip', (label ? label.textContent : link.textContent).replace(/^\s*\+\s*/, '').replace(/\u2197|\(opens in a new tab\)/g, '').trim());
    });
    document.querySelectorAll('.sidebar-toggle').forEach(function (button) {
      button.textContent = '';
      button.appendChild(svg('angles-left', 'toggle-icon toggle-hide'));
      button.appendChild(svg('angles-right', 'toggle-icon toggle-show'));
    });
  })();

  // In the folded rail the words are hidden, so each icon names itself in a
  // tooltip beside it, on hover and on keyboard focus. One element, fixed to
  // the window, because the rail clips anything that pokes out of it.
  (function () {
    var tip = null;
    function folded() {
      return root.classList.contains('sidebar-collapsed') && window.matchMedia('(min-width: 768.02px)').matches;
    }
    function show(target) {
      var text = target.getAttribute('data-tip');
      if (!text || !folded()) return;
      if (!tip) {
        tip = document.createElement('div');
        tip.className = 'rail-tip';
        tip.setAttribute('aria-hidden', 'true');
        document.body.appendChild(tip);
      }
      var box = target.getBoundingClientRect();
      tip.textContent = text;
      tip.style.left = (box.right + 10) + 'px';
      tip.style.top = (box.top + box.height / 2) + 'px';
      tip.classList.add('is-shown');
    }
    function hide() { if (tip) tip.classList.remove('is-shown'); }
    function owner(event) {
      return event.target.closest ? event.target.closest('.sidebar [data-tip]') : null;
    }
    document.addEventListener('mouseover', function (event) { var t = owner(event); if (t) show(t); else hide(); });
    document.addEventListener('focusin', function (event) { var t = owner(event); if (t) show(t); else hide(); });
    document.addEventListener('focusout', hide);
    document.addEventListener('keydown', function (event) { if (event.key === 'Escape') hide(); });
    document.addEventListener('click', hide);
    var sidebar = document.querySelector('.sidebar');
    if (sidebar) sidebar.addEventListener('scroll', hide);
  })();

  // Sidebar collapse, remembered per browser.
  (function () {
    var KEY = 'omnimem-sidebar-collapsed';
    var toggles = document.querySelectorAll('[data-sidebar-toggle]');
    function apply(collapsed) {
      root.classList.toggle('sidebar-collapsed', collapsed);
      toggles.forEach(function (btn) {
        btn.setAttribute('aria-expanded', String(!collapsed));
        if (btn.classList.contains('sidebar-toggle')) {
          btn.setAttribute('aria-label', collapsed ? 'Show the menu' : 'Hide the menu');
          btn.setAttribute('data-tip', collapsed ? 'Show the menu' : 'Hide the menu');
          btn.removeAttribute('title');
        }
      });
    }
    toggles.forEach(function (btn) {
      btn.addEventListener('click', function () {
        var collapsed = !root.classList.contains('sidebar-collapsed');
        try { localStorage.setItem(KEY, collapsed ? '1' : '0'); } catch (e) {}
        apply(collapsed);
        // The same button undoes it, at the top of the rail.
        var toggle = document.querySelector('.sidebar-toggle');
        if (toggle) toggle.focus();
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
