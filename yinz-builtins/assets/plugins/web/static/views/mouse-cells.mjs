// A program in mode 1016 wants the pixels of its own cells, which this page does not know.
// Report cells instead, as in mode 1006. The server converts them to the program's pixels.
// xterm has no public control over the encoding.
export function reportMouseInCells(term) {
  const service = term._core.coreMouseService;
  const encoding = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(service), 'activeEncoding');
  Object.defineProperty(service, 'activeEncoding', {
    get() { return encoding.get.call(this); },
    set(name) { encoding.set.call(this, name === 'SGR_PIXELS' ? 'SGR' : name); },
  });
}
