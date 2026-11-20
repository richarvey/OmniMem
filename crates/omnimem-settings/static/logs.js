// The Logs page's in-browser scan. When a file is chosen, the scrub gate
// (the same rules the server runs, compiled to WebAssembly) reads it here,
// before anything is sent, and shows a count for each rule. It never shows
// what it found, and the file isn't uploaded until Import is pressed.
//
// This is a courtesy to the person, not a gate anything relies on: the
// server scans every upload again when it arrives. So when the browser
// can't run it (an old browser, a zip, a very large file) the page says so
// and Import still works.
(function () {
  var form = document.querySelector('[data-log-upload]');
  var out = document.getElementById('log-scan');
  if (!form || !out) return;
  var input = form.querySelector('input[type="file"]');
  if (!input) return;
  // Past this the page would hold several copies of the file in memory.
  var MAX_BYTES = 256 * 1024 * 1024;
  var gate = null;
  // The server has a rule file of its own that the browser isn't sent.
  var rulesFileOnArrival = false;

  function clear(node) {
    while (node.firstChild) node.removeChild(node.firstChild);
  }

  function say(text) {
    clear(out);
    var p = document.createElement('p');
    p.textContent = text;
    out.appendChild(p);
  }

  function hex(bytes) {
    var s = '';
    for (var i = 0; i < bytes.length; i++) s += (bytes[i] < 16 ? '0' : '') + bytes[i].toString(16);
    return s;
  }

  // The module's exports take and give UTF-8 in its own memory: a pointer
  // and a length in, and (pointer << 32 | length) out.
  function call(wasm, fn, bytes) {
    var ptr = 0;
    if (bytes && bytes.length) {
      ptr = wasm.omm_alloc(bytes.length);
      new Uint8Array(wasm.memory.buffer, ptr, bytes.length).set(bytes);
    }
    var packed = bytes ? fn(ptr, bytes.length) : fn();
    if (bytes && bytes.length) wasm.omm_free(ptr, bytes.length);
    // As unsigned: a pointer in the top half of the address space would
    // otherwise come out negative.
    packed = BigInt.asUintN(64, packed);
    var at = Number(packed >> 32n);
    var len = Number(packed & 0xffffffffn);
    var text = new TextDecoder().decode(new Uint8Array(wasm.memory.buffer, at, len));
    wasm.omm_free(at, len);
    return text;
  }

  // The pieces of a line the gate should read. A session log is JSON Lines,
  // and what matters is the text inside each record: scanning the raw line
  // would have a key such as "sessionId" beside its value read as "a secret
  // named session id". So a line that is JSON is taken apart and each string
  // in it scanned on its own, which is how the server reads it too. A line
  // that isn't JSON is scanned as it stands.
  var encoder = new TextEncoder();
  function pieces(line) {
    var value;
    try {
      value = JSON.parse(new TextDecoder().decode(line));
    } catch (e) {
      return [line];
    }
    var found = [];
    var stack = [value];
    while (stack.length && found.length < 5000) {
      var item = stack.pop();
      if (typeof item === 'string') {
        if (item.length >= 8) found.push(encoder.encode(item));
      } else if (item && typeof item === 'object') {
        var values = Array.isArray(item) ? item : Object.keys(item).map(function (k) { return item[k]; });
        for (var i = values.length - 1; i >= 0; i--) stack.push(values[i]);
      }
    }
    return found;
  }

  async function load() {
    if (gate) return gate;
    var settings = await (await fetch(form.getAttribute('data-gate'), { credentials: 'same-origin' })).json();
    var module = await WebAssembly.instantiate(
      await (await fetch(form.getAttribute('data-wasm'))).arrayBuffer(), {});
    var wasm = module.instance.exports;
    var key = new Uint8Array(32);
    crypto.getRandomValues(key);
    var config = {
      key: hex(key),
      rules: (settings.rules || []).join('\n'),
      pii: settings.pii || 'off',
      quarantine_blocks: settings.quarantine_blocks
    };
    var answer = JSON.parse(call(wasm, wasm.omm_configure, new TextEncoder().encode(JSON.stringify(config))));
    if (!answer.ok) throw new Error(answer.error || 'the rules could not be loaded');
    rulesFileOnArrival = !!settings.rules_file_on_arrival;
    gate = wasm;
    return gate;
  }

  function show(name, report, lines) {
    clear(out);
    var rules = Object.keys(report.counts || {}).sort();
    var total = 0;
    rules.forEach(function (rule) { total += report.counts[rule]; });
    var summary = document.createElement('p');
    summary.textContent = total === 0
      ? 'Scanned ' + name + ' here, before sending anything: ' + lines + ' lines, and nothing the gate would take out.'
      : 'Scanned ' + name + ' here, before sending anything: ' + lines + ' lines. The gate found ' + total + (total === 1 ? ' thing' : ' things') + ' to take out.';
    out.appendChild(summary);
    if (rules.length) {
      var table = document.createElement('table');
      table.className = 'data-table compact-table';
      var caption = document.createElement('caption');
      caption.className = 'visually-hidden';
      caption.textContent = 'What the gate found, by rule';
      table.appendChild(caption);
      var head = table.createTHead().insertRow();
      ['Rule', 'Found'].forEach(function (label) {
        var th = document.createElement('th');
        th.scope = 'col';
        th.textContent = label;
        head.appendChild(th);
      });
      var body = table.createTBody();
      rules.forEach(function (rule) {
        var row = body.insertRow();
        var cell = document.createElement('th');
        cell.scope = 'row';
        cell.className = 'mono';
        cell.textContent = rule;
        row.appendChild(cell);
        row.insertCell().textContent = String(report.counts[rule]);
      });
      out.appendChild(table);
    }
    if (report.dropped_segments) {
      var dropped = document.createElement('p');
      dropped.textContent = report.dropped_segments + (report.dropped_segments === 1 ? ' piece' : ' pieces') + ' would be dropped whole (a private key, or a .env file printed out).';
      out.appendChild(dropped);
    }
    var note = document.createElement('p');
    note.className = 'field-help';
    note.textContent = 'Nothing has been sent. A log often holds the same text more than once, so this can be more than the number taken out of what is kept. Import reads the file again on arrival, with the same rules'
      + (rulesFileOnArrival ? ', and with the extra rules file in your settings (SCRUB_RULES_FILE), which this preview is without.' : '.');
    out.appendChild(note);
  }

  input.addEventListener('change', async function () {
    var file = input.files && input.files[0];
    if (!file) { clear(out); return; }
    if (typeof WebAssembly !== 'object' || typeof BigInt !== 'function') {
      say('This browser can\'t scan the file here. It is scanned when it arrives.');
      return;
    }
    if (/\.(zip|zst)$/i.test(file.name)) {
      say('A compressed file can\'t be scanned here. It is unpacked and scanned when it arrives.');
      return;
    }
    if (file.size > MAX_BYTES) {
      say('That file is too large to scan here. It is scanned when it arrives.');
      return;
    }
    say('Scanning ' + file.name + ' here, before anything is sent…');
    try {
      var wasm = await load();
      var bytes = new Uint8Array(await file.arrayBuffer());
      call(wasm, wasm.omm_finish, null);
      var start = 0;
      var lines = 0;
      while (start < bytes.length) {
        var end = bytes.indexOf(10, start);
        if (end === -1) end = bytes.length;
        if (end > start) {
          var parts = pieces(bytes.subarray(start, end));
          for (var p = 0; p < parts.length; p++) call(wasm, wasm.omm_scan, parts[p]);
          lines += 1;
          // Let the page breathe on a long file.
          if (lines % 2000 === 0) await new Promise(function (r) { setTimeout(r, 0); });
        }
        start = end + 1;
      }
      // Still the same file? A person can pick another while this runs.
      if (input.files[0] !== file) return;
      show(file.name, JSON.parse(call(wasm, wasm.omm_finish, null)), lines);
    } catch (e) {
      say('The file couldn\'t be scanned here. It is scanned when it arrives.');
    }
  });
})();
