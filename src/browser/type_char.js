// Types one character ("\n" is Enter) into the focused contenteditable.
//
// Obscura's Input domain only edits <input> and <textarea>, and its execCommand
// does nothing, so this replays what a browser does for one keystroke: the
// events an editor listens to, then the native insertion unless one of them was
// cancelled. React derives onBeforeInput, which Draft.js uses, from `keypress`
// here because Obscura has no TextEvent.
async function (char) {
  const focused = document.activeElement;
  const editor = focused && focused.closest('[contenteditable]:not([contenteditable="false"])');
  if (!editor) throw new Error('the focused element is not editable');
  // Page shortcuts skip editable targets by asking `isContentEditable`, which Obscura does not
  // implement: without it X takes "n" for "new post" and the letter is lost.
  if (!focused.isContentEditable) {
    Object.defineProperty(focused, 'isContentEditable', { configurable: true, value: true });
  }
  const enter = char === '\n';
  const code = char.codePointAt(0);
  const init = { bubbles: true, cancelable: true, composed: true };
  const send = (event, extra) => {
    for (const name in extra) Object.defineProperty(event, name, { value: extra[name] });
    return focused.dispatchEvent(event);
  };
  const key = (type, keyCode, charCode) => new KeyboardEvent(type, {
    ...init, key: enter ? 'Enter' : char, code: enter ? 'Enter' : '', keyCode, charCode, which: keyCode,
  });

  // Enter's caret must follow what the editor rendered, so look it up each time.
  const selection = getSelection();
  const inside = () => selection.rangeCount && editor.contains(selection.anchorNode);
  const caretToEnd = () => {
    let node = editor;
    while (node.lastChild) node = node.lastChild;
    if (node.nodeType === 3) return selection.collapse(node, node.length);
    if (node === editor) return selection.collapse(editor, 0);
    const parent = node.parentNode;
    const index = Array.prototype.indexOf.call(parent.childNodes, node);
    // A trailing <br> only keeps an empty line open: type before it.
    selection.collapse(parent, node.localName === 'br' && !node.previousSibling ? index : index + 1);
  };
  if (!inside()) caretToEnd();

  const virtualKey = enter ? 13 : /^[a-z0-9 ]$/i.test(char) ? char.toUpperCase().charCodeAt(0) : 0;
  const inputType = enter ? 'insertLineBreak' : 'insertText';
  const data = enter ? null : char;
  const proceed = send(key('keydown', virtualKey, 0))
    // `char` lets React read characters outside the BMP, which `which` cannot hold.
    && send(key('keypress', enter ? 13 : code, enter ? 13 : code), code > 0xffff ? { char } : {})
    && send(new InputEvent('beforeinput', { ...init, data, inputType }));
  if (proceed) {
    if (!inside()) caretToEnd();
    const range = selection.getRangeAt(0);
    range.deleteContents();
    let { startContainer: node, startOffset: offset } = range;
    if (enter) {
      const br = document.createElement('br');
      range.insertNode(br);
      const index = Array.prototype.indexOf.call(br.parentNode.childNodes, br);
      selection.collapse(br.parentNode, index + 1);
    } else {
      if (node.nodeType !== 3) {
        const text = document.createTextNode('');
        const next = node.childNodes[offset];
        if (next && next.localName === 'br' && !next.nextSibling && !next.previousSibling) next.remove();
        node.insertBefore(text, node.childNodes[offset] || null);
        [node, offset] = [text, 0];
      }
      node.insertData(offset, char);
      selection.collapse(node, offset + char.length);
    }
    send(new InputEvent('input', { ...init, cancelable: false, data, inputType }));
  }
  send(key('keyup', virtualKey, 0));
  // Let the editor render before the next character.
  await new Promise(done => setTimeout(done, 0));
}
