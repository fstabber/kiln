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
  function actWithPosition(a) {
    if (!a.ref || !['click', 'hover', 'type', 'select'].includes(a.kind)) return {text: act(a)};
    const el = target(a.ref);
    el.scrollIntoView({block: 'center', inline: 'center', behavior: 'instant'});
    const box = el.getBoundingClientRect();
    return {x: box.left + box.width / 2, y: box.top + box.height / 2, text: act(a)};
  }
  return {snapshot, act, matches, actWithPosition};
})();
