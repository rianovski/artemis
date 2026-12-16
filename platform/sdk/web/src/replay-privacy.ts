export interface ReplayEvent { type: number; timestamp: number; data: Record<string, unknown> }
type ObjectValue = Record<string, any>;
const tags = new Set('html head body div span p a button input textarea select option form label main nav header footer section article aside ul ol li table thead tbody tfoot tr td th h1 h2 h3 h4 h5 h6 br hr pre code strong em b i small details summary dialog fieldset legend progress meter dl dt dd figure figcaption'.split(' '));
const properties = 'display position top right bottom left width height min-width min-height max-width max-height margin-top margin-right margin-bottom margin-left padding-top padding-right padding-bottom padding-left box-sizing overflow overflow-x overflow-y flex-direction flex-wrap flex-grow flex-shrink flex-basis align-items align-self justify-content gap row-gap column-gap grid-template-columns grid-template-rows grid-column grid-row color background-color border-top-width border-right-width border-bottom-width border-left-width border-style border-color border-radius font-size font-weight font-style line-height letter-spacing text-align white-space word-break visibility opacity z-index'.split(' ');
const cssWords = new Set('px em rem vw vh vmin vmax ch ex rgb rgba hsl hsla calc min max clamp minmax repeat fit-content auto none normal inherit initial unset block inline inline-block inline-flex inline-grid flex grid table table-row table-cell table-caption table-header-group table-footer-group table-row-group table-column table-column-group list-item contents flow-root static relative absolute fixed sticky border-box content-box hidden visible collapse scroll clip row column row-reverse column-reverse nowrap wrap wrap-reverse start end flex-start flex-end center baseline stretch space-between space-around space-evenly left right justify solid dashed dotted double groove ridge inset outset transparent currentcolor bold bolder lighter italic oblique uppercase lowercase capitalize break-all keep-all break-word pre pre-wrap pre-line break-spaces pointer all both span fr subgrid auto-fill auto-fit safe unsafe fit-content max-content min-content'.split(' '));
const object = (value: unknown): value is ObjectValue => !!value && typeof value === 'object' && !Array.isArray(value);
const number = (value: unknown, limit = 10_000_000): value is number => typeof value === 'number' && Number.isFinite(value) && Math.abs(value) <= limit;
const integer = (value: unknown): value is number => number(value, Number.MAX_SAFE_INTEGER) && Number.isInteger(value);
const mask = (value: unknown) => typeof value === 'string' ? value.slice(0, 1024).replace(/\S/g, '*') : '';
function safeStyleValue(value: string): boolean {
  return value.length <= 128 && /^[a-zA-Z0-9 .,%()/#-]*$/.test(value) && !/url|var|attr|expression|image|paint/i.test(value)
    && !(value.replace(/#[a-f0-9]+/gi, '').match(/[a-zA-Z][a-zA-Z-]*/g) ?? []).some(word => !cssWords.has(word));
}
function storedStyle(value: unknown): string {
  if (typeof value !== 'string' || value.length > 16_384) return '';
  return value.split(';').slice(0, 64).flatMap(declaration => {
    const parts = declaration.split(':');
    if (parts.length !== 2) return [];
    const property = parts[0]!.trim(), value = parts[1]!.trim();
    return properties.includes(property) && safeStyleValue(value) ? [`${property}:${value}`] : [];
  }).join(';');
}

/** Reconstruct from an allowlist; raw rrweb attributes and CSS never enter the upload queue. */
export function sanitizeReplayEvent(raw: unknown, lookup: (id: number) => Node | null, allowStoredStyles = false): ReplayEvent | undefined {
  if (!object(raw) || !integer(raw.timestamp) || raw.timestamp < 0 || raw.timestamp > 253_402_300_799_000 || !object(raw.data)) return;
  let visited = 0;
  function style(id: number): string {
    const node = lookup(id);
    if (!node || node.nodeType !== 1) return '';
    try {
      const element = node as Element;
      const computed = element.ownerDocument.defaultView?.getComputedStyle(element);
      if (!computed) return '';
      return properties.flatMap(property => {
        const value = computed.getPropertyValue(property);
        // No URLs, strings, custom properties, escapes, or arbitrary identifiers.
        if (!safeStyleValue(value)) return [];
        return [`${property}:${value}`];
      }).join(';');
    } catch { return ''; }
  }
  function attributes(id: number, original: ObjectValue = {}): ObjectValue {
    const result: ObjectValue = { style: allowStoredStyles ? storedStyle(original.style) : style(id) };
    for (const key of ['rr_width', 'rr_height']) {
      if (typeof original[key] === 'string' && /^\d{1,7}(\.\d{1,3})?px$/.test(original[key])) result[key] = original[key];
    }
    return result;
  }
  function node(value: unknown, depth = 0): ObjectValue {
    if (!object(value) || !integer(value.id) || ++visited > 2048 || depth > 18) throw new Error('snapshot complexity limit');
    const common = { id: value.id, ...(value.isShadow ? { isShadow: true } : {}) };
    switch (value.type) {
      case 0: return { ...common, type: 0, childNodes: children(value.childNodes, depth), ...(value.compatMode === 'BackCompat' ? { compatMode: 'BackCompat' } : {}) };
      case 1: return { ...common, type: 1, name: 'html', publicId: '', systemId: '' };
      case 2: {
        const tagName = tags.has(value.tagName) ? value.tagName : 'div';
        const attrs = attributes(value.id, object(value.attributes) ? value.attributes : {});
        if (tagName === 'input') { attrs.type = 'text'; attrs.value = '***'; attrs.disabled = ''; }
        return { ...common, type: 2, tagName, attributes: attrs, childNodes: children(value.childNodes, depth), ...(value.isShadowHost ? { isShadowHost: true } : {}) };
      }
      case 3: return { ...common, type: 3, textContent: mask(value.textContent) };
      case 4: return { ...common, type: 4, textContent: '' };
      case 5: return { ...common, type: 5, textContent: '' };
      default: throw new Error('unsupported node');
    }
  }
  function children(value: unknown, depth: number): ObjectValue[] {
    if (!Array.isArray(value) || value.length > 2048) throw new Error('invalid children');
    return value.map(child => node(child, depth + 1));
  }
  const data = raw.data;
  const event = (type: number, value: ObjectValue): ReplayEvent => ({ type, timestamp: raw.timestamp, data: value });
  if (raw.type === 4 && number(data.width) && number(data.height)) return event(4, { href: 'about:blank', width: data.width, height: data.height });
  if (raw.type === 2) return event(2, { node: node(data.node), initialOffset: { top: number(data.initialOffset?.top) ? data.initialOffset.top : 0, left: number(data.initialOffset?.left) ? data.initialOffset.left : 0 } });
  if (raw.type !== 3) return;
  if (data.source === 0) {
    const list = (key: string): ObjectValue[] => {
      if (!Array.isArray(data[key]) || data[key].length > 2048 || !data[key].every(object)) throw new Error('invalid mutation');
      return data[key];
    };
    return event(3, { source: 0,
      texts: list('texts').filter(v => integer(v.id)).map(v => ({ id: v.id, value: mask(v.value) })),
      attributes: list('attributes').filter(v => integer(v.id)).map(v => ({ id: v.id, attributes: attributes(v.id, object(v.attributes) ? v.attributes : {}) })),
      removes: list('removes').filter(v => integer(v.id) && integer(v.parentId)).map(v => ({ id: v.id, parentId: v.parentId, ...(v.isShadow ? { isShadow: true } : {}) })),
      adds: list('adds').filter(v => integer(v.parentId) && (v.nextId === null || integer(v.nextId))).map(v => ({ parentId: v.parentId, nextId: v.nextId, node: node(v.node) })),
    });
  }
  if ([1, 6, 12].includes(data.source) && Array.isArray(data.positions) && data.positions.length <= 256) {
    return event(3, { source: data.source, positions: data.positions.filter((v: unknown) => object(v) && integer(v.id) && number(v.x) && number(v.y) && number(v.timeOffset)).map((v: ObjectValue) => ({ id: v.id, x: v.x, y: v.y, timeOffset: v.timeOffset })) });
  }
  if (data.source === 2 && integer(data.id) && integer(data.type) && data.type >= 0 && data.type <= 10 && number(data.x) && number(data.y)) return event(3, { source: 2, id: data.id, type: data.type, x: data.x, y: data.y });
  if (data.source === 3 && integer(data.id) && number(data.x) && number(data.y)) return event(3, { source: 3, id: data.id, x: data.x, y: data.y });
  if (data.source === 4 && number(data.width) && number(data.height)) return event(3, { source: 4, width: data.width, height: data.height });
  if (data.source === 5 && integer(data.id)) return event(3, { source: 5, id: data.id, text: '***', isChecked: false });
}
