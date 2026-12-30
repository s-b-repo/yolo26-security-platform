'use strict';

(() => {
  // ─── Constants & Domain Metadata ────────────────────────────────────────

  const POLL_FAST_MS = 3000;
  const POLL_CAMERAS_MS = 8000;
  const POLL_SLOW_MS = 15000;
  const POLL_SSE_RECONCILE_MS = 15000;
  const EVENTS_LIMIT = 50;
  const TRACKS_LIMIT = 120;
  const AUDIT_LIMIT = 50;
  const MAX_POLYGON_VERTICES = 256;

  const ID_RE = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,63}$/;
  const FILTER_TOKEN_RE = /^[A-Za-z0-9][A-Za-z0-9_.:-]{0,63}$/;
  const RESOLUTION_RE = /^[1-9]\d{1,4}x[1-9]\d{1,4}$/;
  const SAFE_FILENAME_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;

  const TAB_SHORTCUT_ORDER = ['dashboard', 'cameras', 'events', 'tracks', 'rules', 'models', 'architecture', 'ops'];
  const AUDIT_RESOURCE_TYPES = ['camera', 'event', 'rule', 'model', 'webhook', 'maintenance'];
  const AUDIT_RESOURCE_BADGE = {
    camera: 'badge--emerald',
    event: 'badge--red',
    rule: 'badge--amber',
    model: 'badge--teal',
    webhook: 'badge--orange',
    maintenance: 'badge--zinc',
  };
  const WEBHOOK_EVENT_SUGGESTIONS = [
    'weapon_person_association',
    'weapon_detection',
    'zone_intrusion',
    'loitering',
    'perimeter_breach',
    'person_detection',
  ];

  const SEVERITY_ORDER = ['critical', 'high', 'suspicious', 'info'];
  const SEVERITY_STACK_ORDER = ['info', 'suspicious', 'high', 'critical'];

  const SEVERITY_META = {
    critical: { label: 'CRITICAL', hex: '#ef4444', badge: 'badge--critical', dot: '#ef4444', feed: 'feed-item--critical' },
    high: { label: 'HIGH', hex: '#f59e0b', badge: 'badge--high', dot: '#f59e0b', feed: 'feed-item--high' },
    suspicious: { label: 'SUSPICIOUS', hex: '#facc15', badge: 'badge--suspicious', dot: '#facc15', feed: 'feed-item--suspicious' },
    info: { label: 'INFO', hex: '#a1a1aa', badge: 'badge--info', dot: '#a1a1aa', feed: 'feed-item--info' },
  };

  const STATUS_META = {
    open: { label: 'OPEN', badge: 'badge--open' },
    acknowledged: { label: 'ACK', badge: 'badge--acknowledged' },
    dismissed: { label: 'DISMISSED', badge: 'badge--dismissed' },
    escalated: { label: 'ESCALATED', badge: 'badge--escalated' },
    resolved: { label: 'RESOLVED', badge: 'badge--resolved' },
    active: { label: 'ACTIVE', badge: 'badge--active' },
    ended: { label: 'ENDED', badge: 'badge--ended' },
  };

  const CAMERA_STATUS_META = {
    online: { label: 'ONLINE', badge: 'badge--online', dot: '#10b981' },
    degraded: { label: 'DEGRADED', badge: 'badge--degraded', dot: '#f59e0b' },
    offline: { label: 'OFFLINE', badge: 'badge--offline', dot: '#ef4444' },
  };

  const TIER_META = {
    'yolo26n-edge': { label: 'n-edge', badge: 'badge--emerald' },
    'yolo26s-server': { label: 's-server', badge: 'badge--amber' },
    'yolo26l-central': { label: 'l-central', badge: 'badge--orange' },
    edge: { label: 'edge', badge: 'badge--emerald' },
    server: { label: 'server', badge: 'badge--amber' },
    central: { label: 'central', badge: 'badge--orange' },
  };

  const ZONE_META = {
    restricted: { badge: 'badge--red', color: '#ef4444' },
    flow: { badge: 'badge--amber', color: '#f59e0b' },
    public: { badge: 'badge--emerald', color: '#10b981' },
  };

  const MODEL_STATUS_META = {
    active: { label: 'ACTIVE', badge: 'badge--active' },
    shadow: { label: 'SHADOW', badge: 'badge--shadow' },
    archived: { label: 'ARCHIVED', badge: 'badge--archived' },
    training: { label: 'TRAINING', badge: 'badge--training' },
  };

  const FORMAT_META = {
    pytorch: 'badge--orange',
    onnx: 'badge--emerald',
    tensorrt: 'badge--red',
  };

  const KIND_BADGE = {
    source: 'badge--emerald',
    service: 'badge--zinc',
    ai: 'badge--amber',
    ai_output: 'badge--orange',
    logic: 'badge--yellow',
    output: 'badge--red',
    compute: 'badge--teal',
    data_store: 'badge--lime',
    presentation: 'badge--emerald',
    consumer: 'badge--zinc',
    intermediate: 'badge--teal',
    optional_ai: 'badge--muted',
    optional_logic: 'badge--muted',
  };

  const RULE_FIELDS = [
    'objectType',
    'confidence',
    'framesConfirmed',
    'associatedPerson',
    'zoneType',
    'zoneName',
    'zoneDwellSeconds',
    'afterHours',
  ];
  const RULE_OPS = ['==', '!=', '>', '>=', '<', 'in', 'exists', 'missing'];
  const RULE_ACTIONS = ['raise_alert', 'notify_security', 'escalate_immediately', 'lockdown_zone'];
  const NUMERIC_RULE_FIELDS = new Set(['confidence', 'framesConfirmed', 'zoneDwellSeconds', 'associatedPerson']);
  const ORIENTATIONS = ['fixed-dome', 'fixed-bullet', 'ptz', 'fisheye'];
  const MODEL_TIERS = ['yolo26n-edge', 'yolo26s-server', 'yolo26l-central'];
  const MODEL_VARIANTS = ['yolo26n', 'yolo26s', 'yolo26m', 'yolo26l', 'yolo26x'];
  const REGISTRY_TIERS = ['edge', 'server', 'central'];
  const REGISTRY_FORMATS = ['onnx', 'tensorrt', 'pytorch'];

  const OPERATOR_ACTIONS = [
    { status: 'acknowledged', label: 'ACKNOWLEDGE', cls: 'btn-emerald' },
    { status: 'escalated', label: 'ESCALATE', cls: 'btn-orange' },
    { status: 'dismissed', label: 'DISMISS', cls: 'btn-ghost' },
    { status: 'resolved', label: 'RESOLVE', cls: 'btn-teal' },
  ];

  // ─── Safe DOM & SVG Helpers (strict DOM nodes only) ─────────────────────

  const SVG_NS = 'http://www.w3.org/2000/svg';

  function appendChildren(parent, children) {
    for (const child of children) {
      if (child === null || child === undefined || child === false) continue;
      if (Array.isArray(child)) {
        appendChildren(parent, child);
      } else if (child instanceof Node) {
        parent.appendChild(child);
      } else {
        parent.appendChild(document.createTextNode(String(child)));
      }
    }
  }

  function el(tag, props, ...children) {
    const node = document.createElement(tag);
    if (props) {
      for (const [key, val] of Object.entries(props)) {
        if (val === null || val === undefined || val === false) continue;
        if (key === 'className' || key === 'class') {
          node.className = String(val);
        } else if (key === 'style' && typeof val === 'object') {
          for (const [sk, sv] of Object.entries(val)) {
            if (sv !== null && sv !== undefined) node.style[sk] = String(sv);
          }
        } else if (key === 'dataset' && typeof val === 'object') {
          for (const [dk, dv] of Object.entries(val)) {
            if (dv !== null && dv !== undefined) node.dataset[dk] = String(dv);
          }
        } else if (key.startsWith('on') && typeof val === 'function') {
          node.addEventListener(key.slice(2).toLowerCase(), val);
        } else if (key === 'value') {
          node.value = String(val);
        } else if (key === 'checked') {
          node.checked = Boolean(val);
        } else if (key === 'selected') {
          node.selected = Boolean(val);
        } else if (key === 'disabled' || key === 'required' || key === 'hidden' || key === 'readOnly') {
          node[key] = Boolean(val);
        } else if (val === true) {
          node.setAttribute(key, '');
        } else {
          node.setAttribute(key, String(val));
        }
      }
    }
    appendChildren(node, children);
    return node;
  }

  function svgEl(tag, attrs, ...children) {
    const node = document.createElementNS(SVG_NS, tag);
    if (attrs) {
      for (const [k, v] of Object.entries(attrs)) {
        if (v === null || v === undefined || v === false) continue;
        node.setAttribute(k, String(v));
      }
    }
    appendChildren(node, children);
    return node;
  }

  function clear(node) {
    if (node) node.replaceChildren();
  }

  // ─── Safe URL Validation ────────────────────────────────────────────────

  function safeMediaUrl(raw) {
    if (typeof raw !== 'string') return null;
    const s = raw.trim();
    if (!s || s.length > 512) return null;
    if (s.startsWith('/') && !s.startsWith('//') && !/[\s\\]/.test(s)) {
      return s;
    }
    try {
      const parsed = new URL(s);
      if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
        return parsed.href;
      }
    } catch {
      return null;
    }
    return null;
  }

  function resolveEventSnapshot(event) {
    const raw = event && event.evidence ? event.evidence.snapshot : null;
    if (!raw || typeof raw !== 'string') return null;
    const trimmed = raw.trim();
    if (!trimmed) return null;
    const direct = safeMediaUrl(trimmed);
    if (direct) return direct;
    if (SAFE_FILENAME_RE.test(trimmed) && event && event.id) {
      return `/api/evidence/${encodeURIComponent(event.id)}/${encodeURIComponent(trimmed)}`;
    }
    return null;
  }

  function safeExternalUrl(raw) {
    if (typeof raw !== 'string') return null;
    try {
      const parsed = new URL(raw.trim());
      if (parsed.protocol === 'https:' || parsed.protocol === 'http:') {
        return parsed.href;
      }
    } catch {
      return null;
    }
    return null;
  }

  // ─── Inline SVG Icons ───────────────────────────────────────────────────

  const ICONS = {
    siren: [
      ['path', { d: 'M7 18v-6a5 5 0 1 1 10 0v6' }],
      ['path', { d: 'M5 21a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-1a2 2 0 0 0-2-2H7a2 2 0 0 0-2 2z' }],
      ['path', { d: 'M21 12h1' }],
      ['path', { d: 'M2 12h1' }],
      ['path', { d: 'M12 2v1' }],
      ['path', { d: 'M12 12v6' }],
    ],
    shieldCheck: [
      ['path', { d: 'M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z' }],
      ['path', { d: 'm9 12 2 2 4-4' }],
    ],
    shieldAlert: [
      ['path', { d: 'M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z' }],
      ['path', { d: 'M12 8v4' }],
      ['path', { d: 'M12 16h.01' }],
    ],
    activity: [
      ['path', { d: 'M22 12h-2.48a2 2 0 0 0-1.93 1.46l-2.35 8.36a.25.25 0 0 1-.48 0L9.24 2.18a.25.25 0 0 0-.48 0l-2.35 8.36A2 2 0 0 1 4.49 12H2' }],
    ],
    person: [
      ['circle', { cx: '12', cy: '5', r: '1.5' }],
      ['path', { d: 'm9 20 3-6 3 6' }],
      ['path', { d: 'm6 8 6 2 6-2' }],
      ['path', { d: 'M12 10v4' }],
    ],
    user: [
      ['path', { d: 'M19 21v-2a4 4 0 0 0-4-4H9a4 4 0 0 0-4 4v2' }],
      ['circle', { cx: '12', cy: '7', r: '4' }],
    ],
    users: [
      ['path', { d: 'M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2' }],
      ['circle', { cx: '9', cy: '7', r: '4' }],
      ['path', { d: 'M22 21v-2a4 4 0 0 0-3-3.87' }],
      ['path', { d: 'M16 3.13a4 4 0 0 1 0 7.75' }],
    ],
    crosshair: [
      ['circle', { cx: '12', cy: '12', r: '10' }],
      ['line', { x1: '22', x2: '18', y1: '12', y2: '12' }],
      ['line', { x1: '6', x2: '2', y1: '12', y2: '12' }],
      ['line', { x1: '12', x2: '12', y1: '6', y2: '2' }],
      ['line', { x1: '12', x2: '12', y1: '22', y2: '18' }],
    ],
    cameraOff: [
      ['line', { x1: '2', x2: '22', y1: '2', y2: '22' }],
      ['path', { d: 'M7 7H4a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h16' }],
      ['path', { d: 'M9.5 4h5L17 7h3a2 2 0 0 1 2 2v7.5' }],
    ],
    cctv: [
      ['path', { d: 'M16.75 12h3.632a1 1 0 0 1 .894 1.447l-2.034 4.069a1 1 0 0 1-1.708.134l-2.124-2.97' }],
      ['path', { d: 'M17.106 9.053a1 1 0 0 1 .447 1.341l-3.106 6.211a1 1 0 0 1-1.342.447L3.61 12.3a2.92 2.92 0 0 1-1.3-3.91L3.69 5.6a2.92 2.92 0 0 1 3.92-1.3z' }],
      ['path', { d: 'M2 19h3.76a2 2 0 0 0 1.8-1.1L9 15' }],
      ['path', { d: 'M2 21v-4' }],
    ],
    mapPin: [
      ['path', { d: 'M20 10c0 4.993-5.539 10.193-7.399 11.799a1 1 0 0 1-1.202 0C9.539 20.193 4 14.993 4 10a8 8 0 0 1 16 0' }],
      ['circle', { cx: '12', cy: '10', r: '3' }],
    ],
    plus: [
      ['path', { d: 'M5 12h14' }],
      ['path', { d: 'M12 5v14' }],
    ],
    x: [
      ['path', { d: 'M18 6 6 18' }],
      ['path', { d: 'm6 6 12 12' }],
    ],
    trash: [
      ['path', { d: 'M3 6h18' }],
      ['path', { d: 'M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6' }],
      ['path', { d: 'M8 6V4c0-1 1-2 2-2h4c1 0 2 1 2 2v2' }],
    ],
    copy: [
      ['rect', { width: '14', height: '14', x: '8', y: '8', rx: '2', ry: '2' }],
      ['path', { d: 'M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2' }],
    ],
    search: [
      ['circle', { cx: '11', cy: '11', r: '8' }],
      ['path', { d: 'm21 21-4.3-4.3' }],
    ],
    chevronLeft: [['path', { d: 'm15 18-6-6 6-6' }]],
    chevronRight: [['path', { d: 'm9 18 6-6-6-6' }]],
    route: [
      ['circle', { cx: '6', cy: '19', r: '3' }],
      ['path', { d: 'M9 19h8.5a3.5 3.5 0 0 0 0-7h-11a3.5 3.5 0 0 1 0-7H15' }],
      ['circle', { cx: '18', cy: '5', r: '3' }],
    ],
    knife: [
      ['path', { d: 'm8 14-6 6h9v-3' }],
      ['path', { d: 'M18.37 3.63 8 14l3 3L21.37 6.63a2.12 2.12 0 1 0-3-3Z' }],
    ],
    car: [
      ['path', { d: 'M19 17h2c.6 0 1-.4 1-1v-3c0-.9-.7-1.7-1.5-1.9C18.7 10.6 16 10 16 10s-1.3-1.4-2.2-2.3c-.5-.4-1.1-.7-1.8-.7H5c-.6 0-1.1.4-1.4.9l-1.4 2.9A3.7 3.7 0 0 0 2 12v4c0 .6.4 1 1 1h2' }],
      ['circle', { cx: '7', cy: '17', r: '2' }],
      ['path', { d: 'M9 17h6' }],
      ['circle', { cx: '17', cy: '17', r: '2' }],
    ],
    backpack: [
      ['path', { d: 'M4 10a4 4 0 0 1 4-4h8a4 4 0 0 1 4 4v10a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2Z' }],
      ['path', { d: 'M9 6V4a2 2 0 0 1 2-2h2a2 2 0 0 1 2 2v2' }],
      ['path', { d: 'M8 21v-5a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v5' }],
    ],
    box: [
      ['path', { d: 'M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z' }],
      ['path', { d: 'm3.3 7 8.7 5 8.7-5' }],
      ['path', { d: 'M12 22V12' }],
    ],
    rules: [
      ['path', { d: 'm3 17 2 2 4-4' }],
      ['path', { d: 'm3 7 2 2 4-4' }],
      ['path', { d: 'M13 6h8' }],
      ['path', { d: 'M13 12h8' }],
      ['path', { d: 'M13 18h8' }],
    ],
    brain: [
      ['path', { d: 'M12 5a3 3 0 1 0-5.997.125 4 4 0 0 0-2.526 5.77 4 4 0 0 0 .556 6.588A4 4 0 1 0 12 18Z' }],
      ['path', { d: 'M12 5a3 3 0 1 1 5.997.125 4 4 0 0 1 2.526 5.77 4 4 0 0 1-.556 6.588A4 4 0 1 1 12 18Z' }],
      ['path', { d: 'M12 5v13' }],
    ],
    clipboardCheck: [
      ['rect', { width: '8', height: '4', x: '8', y: '2', rx: '1', ry: '1' }],
      ['path', { d: 'M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2' }],
      ['path', { d: 'm9 14 2 2 4-4' }],
    ],
    fileDown: [
      ['path', { d: 'M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z' }],
      ['path', { d: 'M14 2v4a2 2 0 0 0 2 2h4' }],
      ['path', { d: 'M12 18v-6' }],
      ['path', { d: 'm9 15 3 3 3-3' }],
    ],
    cpu: [
      ['rect', { width: '16', height: '16', x: '4', y: '4', rx: '2' }],
      ['rect', { width: '6', height: '6', x: '9', y: '9', rx: '1' }],
      ['path', { d: 'M15 2v2' }],
      ['path', { d: 'M15 20v2' }],
      ['path', { d: 'M9 2v2' }],
      ['path', { d: 'M9 20v2' }],
      ['path', { d: 'M2 15h2' }],
      ['path', { d: 'M2 9h2' }],
      ['path', { d: 'M20 15h2' }],
      ['path', { d: 'M20 9h2' }],
    ],
    alertTriangle: [
      ['path', { d: 'm21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3' }],
      ['path', { d: 'M12 9v4' }],
      ['path', { d: 'M12 17h.01' }],
    ],
    arrowUpCircle: [
      ['circle', { cx: '12', cy: '12', r: '10' }],
      ['path', { d: 'm16 12-4-4-4 4' }],
      ['path', { d: 'M12 16V8' }],
    ],
    network: [
      ['rect', { x: '16', y: '16', width: '6', height: '6', rx: '1' }],
      ['rect', { x: '2', y: '16', width: '6', height: '6', rx: '1' }],
      ['rect', { x: '9', y: '2', width: '6', height: '6', rx: '1' }],
      ['path', { d: 'M5 16v-3a1 1 0 0 1 1-1h12a1 1 0 0 1 1 1v3' }],
      ['path', { d: 'M12 12V8' }],
    ],
    gitBranch: [
      ['line', { x1: '6', x2: '6', y1: '3', y2: '15' }],
      ['circle', { cx: '18', cy: '6', r: '3' }],
      ['circle', { cx: '6', cy: '18', r: '3' }],
      ['path', { d: 'M18 9a9 9 0 0 1-9 9' }],
    ],
    layers: [
      ['path', { d: 'm12.83 2.18a2 2 0 0 0-1.66 0L2.6 6.08a1 1 0 0 0 0 1.83l8.58 3.91a2 2 0 0 0 1.66 0l8.58-3.9a1 1 0 0 0 0-1.83Z' }],
      ['path', { d: 'm22 17.65-9.17 4.16a2 2 0 0 1-1.66 0L2 17.65' }],
      ['path', { d: 'm22 12.65-9.17 4.16a2 2 0 0 1-1.66 0L2 12.65' }],
    ],
    info: [
      ['circle', { cx: '12', cy: '12', r: '10' }],
      ['path', { d: 'M12 16v-4' }],
      ['path', { d: 'M12 8h.01' }],
    ],
    fileJson: [
      ['path', { d: 'M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z' }],
      ['path', { d: 'M14 2v4a2 2 0 0 0 2 2h4' }],
      ['path', { d: 'M10 12a1 1 0 0 0-1 1v1a1 1 0 0 1-1 1 1 1 0 0 1 1 1v1a1 1 0 0 0 1 1' }],
      ['path', { d: 'M14 18a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1 1 1 0 0 1-1-1v-1a1 1 0 0 0-1-1' }],
    ],
    fileVideo: [
      ['path', { d: 'M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z' }],
      ['path', { d: 'M14 2v4a2 2 0 0 0 2 2h4' }],
      ['path', { d: 'm10 11 5 3-5 3v-6Z' }],
    ],
    image: [
      ['rect', { width: '18', height: '18', x: '3', y: '3', rx: '2', ry: '2' }],
      ['circle', { cx: '9', cy: '9', r: '2' }],
      ['path', { d: 'm21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21' }],
    ],
    externalLink: [
      ['path', { d: 'M15 3h6v6' }],
      ['path', { d: 'M10 14 21 3' }],
      ['path', { d: 'M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6' }],
    ],
    volume2: [
      ['path', { d: 'M11 4.702a.705.705 0 0 0-1.203-.498L6.413 7.587A1.4 1.4 0 0 1 5.416 8H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.416a1.4 1.4 0 0 1 .997.413l3.383 3.384A.705.705 0 0 0 11 19.298z' }],
      ['path', { d: 'M16 9a5 5 0 0 1 0 6' }],
      ['path', { d: 'M19.364 18.364a9 9 0 0 0 0-12.728' }],
    ],
    volumeX: [
      ['path', { d: 'M11 4.702a.705.705 0 0 0-1.203-.498L6.413 7.587A1.4 1.4 0 0 1 5.416 8H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.416a1.4 1.4 0 0 1 .997.413l3.383 3.384A.705.705 0 0 0 11 19.298z' }],
      ['line', { x1: '22', x2: '16', y1: '9', y2: '15' }],
      ['line', { x1: '16', x2: '22', y1: '9', y2: '15' }],
    ],
    send: [
      ['path', { d: 'm22 2-7 20-4-9-9-4Z' }],
      ['path', { d: 'M22 2 11 13' }],
    ],
    lock: [
      ['rect', { width: '18', height: '11', x: '3', y: '11', rx: '2', ry: '2' }],
      ['path', { d: 'M7 11V7a5 5 0 0 1 10 0v4' }],
    ],
    database: [
      ['ellipse', { cx: '12', cy: '5', rx: '9', ry: '3' }],
      ['path', { d: 'M3 5v14a9 3 0 0 0 18 0V5' }],
      ['path', { d: 'M3 12a9 3 0 0 0 18 0' }],
    ],
    polygon: [
      ['polygon', { points: '12 2 22 9 18 21 6 21 2 9 12 2' }],
    ],
    undo: [
      ['path', { d: 'M3 7v6h6' }],
      ['path', { d: 'M21 17a9 9 0 0 0-9-9 9 9 0 0 0-6 2.3L3 13' }],
    ],
    edit: [
      ['path', { d: 'M12 3H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-7' }],
      ['path', { d: 'M18.375 2.625a1 1 0 0 1 3 3l-9.013 9.014a2 2 0 0 1-.853.505l-2.873.84a.5.5 0 0 1-.62-.62l.84-2.873a2 2 0 0 1 .506-.852z' }],
    ],
    keyboard: [
      ['rect', { width: '20', height: '16', x: '2', y: '4', rx: '2' }],
      ['path', { d: 'M6 8h.01' }],
      ['path', { d: 'M10 8h.01' }],
      ['path', { d: 'M14 8h.01' }],
      ['path', { d: 'M18 8h.01' }],
      ['path', { d: 'M8 12h.01' }],
      ['path', { d: 'M12 12h.01' }],
      ['path', { d: 'M16 12h.01' }],
      ['path', { d: 'M7 16h10' }],
    ],
    webhook: [
      ['path', { d: 'M18 16.98h-5.99c-1.1 0-1.95.94-2.48 1.9A4 4 0 0 1 2 17c.01-.7.2-1.4.57-2' }],
      ['path', { d: 'm6 17 3.13-5.78c.53-.97.1-2.18-.5-3.1a4 4 0 1 1 6.89-4.06' }],
      ['path', { d: 'm12 6 3.13 5.73C15.66 12.7 16.9 13 18 13a4 4 0 0 1 0 8' }],
    ],
  };

  function iconSvg(name, size = 16, cls = '', color = null) {
    const shapes = ICONS[name] || ICONS.box;
    const svg = svgEl('svg', {
      viewBox: '0 0 24 24',
      width: size,
      height: size,
      fill: 'none',
      stroke: color || 'currentColor',
      'stroke-width': '2',
      'stroke-linecap': 'round',
      'stroke-linejoin': 'round',
      class: cls || undefined,
      'aria-hidden': 'true',
    });
    for (const [tag, attrs] of shapes) {
      svg.appendChild(svgEl(tag, attrs));
    }
    return svg;
  }

  // ─── Domain Helpers ─────────────────────────────────────────────────────

  function severityOf(s) {
    return s === 'critical' || s === 'high' || s === 'suspicious' || s === 'info' ? s : 'info';
  }

  function confidenceBand(c) {
    const v = Number(c) || 0;
    if (v < 0.4) return { label: 'IGNORE', hex: '#71717a', badge: 'badge--muted' };
    if (v < 0.65) return { label: 'OBSERVE', hex: '#f59e0b', badge: 'badge--amber' };
    if (v < 0.85) return { label: 'SUSPICIOUS', hex: '#fb923c', badge: 'badge--orange' };
    return { label: 'STRONG', hex: '#10b981', badge: 'badge--emerald' };
  }

  function objectMeta(obj) {
    const o = String(obj || '').toLowerCase();
    if (o === 'firearm' || o === 'gun' || o === 'weapon' || o === 'knife' || o === 'blade' || o === 'other_weapon') {
      return { badge: 'badge--red', hex: '#ef4444' };
    }
    if (o === 'person') {
      return { badge: 'badge--emerald', hex: '#10b981' };
    }
    return { badge: 'badge--zinc', hex: '#a1a1aa' };
  }

  function trackPrefix(objectType) {
    const o = String(objectType || '').toLowerCase();
    if (o === 'person') return 'P';
    if (o === 'firearm' || o === 'gun') return 'F';
    if (o === 'knife' || o === 'blade') return 'K';
    if (o === 'other_weapon' || o === 'weapon') return 'W';
    if (o === 'vehicle' || o === 'car') return 'V';
    if (o === 'backpack' || o === 'bag') return 'B';
    return 'O';
  }

  function eventIconName(type) {
    const t = String(type || '').toLowerCase();
    if (t.includes('weapon') || t.includes('firearm') || t.includes('knife')) return 'crosshair';
    if (t.includes('intrusion') || t.includes('breach')) return 'shieldAlert';
    if (t.includes('crowd')) return 'users';
    if (t.includes('tamper')) return 'cameraOff';
    if (t.includes('loiter')) return 'person';
    if (t.includes('person')) return 'user';
    return 'shieldAlert';
  }

  function objectIconName(objectType) {
    const o = String(objectType || '').toLowerCase();
    if (o === 'firearm' || o === 'gun' || o === 'weapon' || o === 'other_weapon') return 'crosshair';
    if (o === 'knife' || o === 'blade') return 'knife';
    if (o === 'person') return 'person';
    if (o === 'backpack' || o === 'bag') return 'backpack';
    if (o === 'vehicle' || o === 'car') return 'car';
    return 'box';
  }

  function pct(n, digits = 0) {
    if (n === null || n === undefined || Number.isNaN(Number(n))) return '—';
    return `${(Number(n) * 100).toFixed(digits)}%`;
  }

  function utcClock(d) {
    return d.toISOString().slice(11, 19);
  }

  function utcDate(d) {
    return d.toISOString().slice(0, 10);
  }

  function hourLabel(iso) {
    try {
      const d = new Date(iso);
      if (Number.isNaN(d.getTime())) return String(iso);
      return `${String(d.getUTCHours()).padStart(2, '0')}:${String(d.getUTCMinutes()).padStart(2, '0')}`;
    } catch {
      return String(iso);
    }
  }

  function formatTimestamp(iso) {
    if (!iso) return '—';
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return String(iso);
    const months = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
    return `${months[d.getUTCMonth()]} ${d.getUTCDate()} · ${utcClock(d)} UTC`;
  }

  function timeAgo(iso) {
    if (!iso) return '—';
    const ts = new Date(iso).getTime();
    if (Number.isNaN(ts)) return '—';
    const diffSec = Math.round((Date.now() - ts) / 1000);
    if (diffSec < 0) return 'just now';
    if (diffSec < 5) return 'just now';
    if (diffSec < 60) return `${diffSec}s ago`;
    const mins = Math.floor(diffSec / 60);
    if (mins < 60) return `${mins}m ago`;
    const hrs = Math.floor(mins / 60);
    if (hrs < 24) return `${hrs}h ago`;
    const days = Math.floor(hrs / 24);
    return `${days}d ago`;
  }

  function isEventFresh(iso, seconds = 25) {
    const ts = new Date(iso).getTime();
    if (Number.isNaN(ts)) return false;
    return Date.now() - ts < seconds * 1000;
  }

  function conditionToken(c) {
    if (c.op === 'exists' || c.op === 'missing') {
      return `${c.field} ${c.op === 'exists' ? '∃' : '∄'}`;
    }
    let v;
    if (Array.isArray(c.value)) v = c.value.join(', ');
    else if (typeof c.value === 'boolean') v = c.value ? 'true' : 'false';
    else v = String(c.value ?? '');
    const opSym = { '==': '=', '!=': '≠', '>': '>', '>=': '≥', '<': '<', in: '∈' };
    return `${c.field} ${opSym[c.op] || c.op} ${v}`;
  }

  function fmtMetric(key, v) {
    if (v === null || v === undefined) return '—';
    const num = Number(v);
    if (Number.isNaN(num)) return '—';
    if (key === 'latencyMs') return `${num.toFixed(1)} ms`;
    if (key === 'fps') return num.toFixed(0);
    if (key === 'falsePositiveRate' || key === 'falseNegativeRate') return `${(num * 100).toFixed(2)}%`;
    return num.toFixed(3);
  }

  function safeHexColor(c, fallback = '#10b981') {
    return /^#[0-9a-fA-F]{6}$/.test(String(c || '')) ? String(c) : fallback;
  }

  function clamp01(n) {
    return Math.min(1, Math.max(0, n));
  }

  function polygonArea(pts) {
    if (!Array.isArray(pts) || pts.length < 3) return 0;
    let sum = 0;
    for (let i = 0; i < pts.length; i++) {
      const [x1, y1] = pts[i];
      const [x2, y2] = pts[(i + 1) % pts.length];
      sum += x1 * y2 - x2 * y1;
    }
    return Math.abs(sum) * 0.5;
  }

  function normalizeTelemetry(raw) {
    if (!raw || typeof raw !== 'object') return null;
    const inferenceMs = Number(raw.inferenceMs);
    const fps = Number(raw.fps);
    const framesDropped = Number(raw.framesDropped);
    if (!Number.isFinite(inferenceMs) && !Number.isFinite(fps) && !Number.isFinite(framesDropped)) {
      return null;
    }
    return {
      inferenceMs: Number.isFinite(inferenceMs) ? inferenceMs : null,
      fps: Number.isFinite(fps) ? fps : null,
      framesDropped: Number.isFinite(framesDropped) && framesDropped >= 0 ? Math.floor(framesDropped) : 0,
    };
  }

  function formatTelemetryInline(raw) {
    const t = normalizeTelemetry(raw);
    if (!t) return null;
    const parts = [];
    if (t.inferenceMs !== null) parts.push(`${t.inferenceMs.toFixed(1)} ms`);
    if (t.fps !== null) parts.push(`${t.fps.toFixed(1)} fps`);
    return parts.length > 0 ? parts.join(' · ') : null;
  }

  function telemetryRowEl(raw) {
    const t = normalizeTelemetry(raw);
    if (!t) return null;
    const text = formatTelemetryInline(t);
    const children = [];
    if (text) {
      children.push(el('span', { className: 'tabular' }, text));
    }
    if (t.framesDropped > 0) {
      children.push(badgeEl(`${t.framesDropped} dropped`, 'badge--amber badge-sm'));
    }
    if (children.length === 0) return null;
    return el('div', { className: 'cam-telemetry-row', title: 'Live vision worker telemetry' }, ...children);
  }

  function kindLabel(kind) {
    return String(kind || '').replace(/_/g, ' ').toUpperCase();
  }

  // ─── Reusable UI Primitives ─────────────────────────────────────────────

  function badgeEl(text, cls, dotColor = null, pulseDot = false) {
    const children = [];
    if (dotColor) {
      children.push(
        el('span', {
          className: `badge-dot${pulseDot ? ' animate-soc-dot' : ''}`,
          style: { backgroundColor: dotColor },
        })
      );
    }
    children.push(text);
    return el('span', { className: `badge ${cls}` }, ...children);
  }

  function severityBadge(sev) {
    const m = SEVERITY_META[severityOf(sev)];
    return badgeEl(m.label, m.badge, m.dot);
  }

  function statusBadge(st) {
    const key = String(st || '').toLowerCase();
    const m = STATUS_META[key] || { label: String(st || '—').toUpperCase(), badge: 'badge--muted' };
    return badgeEl(m.label, m.badge);
  }

  function cameraStatusBadge(st) {
    const key = String(st || '').toLowerCase();
    const m = CAMERA_STATUS_META[key] || CAMERA_STATUS_META.offline;
    return badgeEl(m.label, m.badge, m.dot, key === 'online');
  }

  function tierChip(tier) {
    const m = TIER_META[tier || ''] || { label: tier || '—', badge: 'badge--muted' };
    return badgeEl(m.label, m.badge);
  }

  function objectChip(obj) {
    if (!obj) return null;
    const m = objectMeta(obj);
    return badgeEl(obj, m.badge);
  }

  function modelStatusBadge(st) {
    const key = String(st || '').toLowerCase();
    const m = MODEL_STATUS_META[key] || MODEL_STATUS_META.archived;
    return badgeEl(m.label, m.badge, key === 'active' ? '#10b981' : null, key === 'active');
  }

  function formatBadge(fmt) {
    const cls = FORMAT_META[String(fmt || '').toLowerCase()] || 'badge--muted';
    return badgeEl(String(fmt || '').toUpperCase(), `${cls} badge-sm`);
  }

  function zoneTypeBadge(type) {
    const m = ZONE_META[type] || { badge: 'badge--zinc' };
    return badgeEl(String(type || '').toUpperCase(), `${m.badge} badge-sm`);
  }

  function confidenceBarEl(value, showLabel = false) {
    const v = clamp01(Number(value) || 0);
    const band = confidenceBand(v);
    const items = [
      el(
        'div',
        { className: 'conf-track' },
        el('div', { className: 'conf-fill', style: { width: `${Math.round(v * 100)}%`, backgroundColor: band.hex } })
      ),
      el('span', { className: 'mono text-zinc-400', style: { fontSize: '10px', flexShrink: '0' } }, `${Math.round(v * 100)}%`),
    ];
    if (showLabel) {
      items.push(badgeEl(band.label, `${band.badge} badge-sm`));
    }
    return el('div', { className: 'conf-bar-wrap' }, ...items);
  }

  function emptyStateEl(iconName, title, hint) {
    return el(
      'div',
      { className: 'empty-state' },
      iconSvg(iconName, 24, 'text-zinc-600'),
      el('div', { className: 'text-zinc-400', style: { fontSize: '13px' } }, title),
      hint ? el('div', { className: 'text-zinc-600', style: { fontSize: '12px' } }, hint) : null
    );
  }

  function metaCellEl(label, valueNode, mono = true) {
    return el(
      'div',
      { style: { minWidth: '0' } },
      el('div', { className: 'section-label', style: { fontSize: '9px', color: 'var(--zinc-600)', marginBottom: '2px' } }, label),
      el(
        'div',
        {
          className: `truncate text-zinc-200${mono ? ' mono' : ''}`,
          style: { fontSize: '12px' },
          title: typeof valueNode === 'string' ? valueNode : undefined,
        },
        valueNode ?? '—'
      )
    );
  }

  function artifactChipEl(name) {
    const lower = String(name || '').toLowerCase();
    const iconName = lower.endsWith('.mp4') || lower.endsWith('.webm') ? 'fileVideo' : lower.endsWith('.json') ? 'fileJson' : 'image';
    return el('span', { className: 'code-chip' }, iconSvg(iconName, 12, 'text-zinc-500'), String(name));
  }

  // ─── Overlays & SVG Visualizations ──────────────────────────────────────

  function zonePolyOverlayEl(zones) {
    if (!Array.isArray(zones) || zones.length === 0) return null;
    const svg = svgEl('svg', { viewBox: '0 0 100 100', preserveAspectRatio: 'none', class: 'overlay-svg' });
    for (const z of zones) {
      if (!Array.isArray(z.polygon) || z.polygon.length < 3) continue;
      const pts = z.polygon.map((p) => `${(Number(p[0]) || 0) * 100},${(Number(p[1]) || 0) * 100}`).join(' ');
      svg.appendChild(
        svgEl('polygon', {
          points: pts,
          fill: z.type === 'restricted' ? 'rgba(239,68,68,0.10)' : 'transparent',
          stroke: /^#[0-9a-fA-F]{6}$/.test(String(z.color || '')) ? z.color : '#10b981',
          'stroke-width': '1.5',
          'stroke-dasharray': z.type === 'flow' ? '5 3' : undefined,
          'vector-effect': 'non-scaling-stroke',
        })
      );
    }
    return svg;
  }

  function detectionOverlayEl(detections) {
    if (!Array.isArray(detections) || detections.length === 0) return null;
    const svg = svgEl('svg', { viewBox: '0 0 100 100', preserveAspectRatio: 'none', class: 'overlay-svg' });
    const labels = [];
    for (const d of detections) {
      if (!d || !d.bbox) continue;
      const hex = objectMeta(d.object).hex;
      const x = clamp01(Number(d.bbox.x) || 0) * 100;
      const y = clamp01(Number(d.bbox.y) || 0) * 100;
      const w = clamp01(Number(d.bbox.w) || 0) * 100;
      const h = clamp01(Number(d.bbox.h) || 0) * 100;
      svg.appendChild(
        svgEl('rect', {
          x,
          y,
          width: w,
          height: h,
          fill: 'none',
          stroke: hex,
          'stroke-width': '1.5',
          'stroke-dasharray': '4 2',
          'vector-effect': 'non-scaling-stroke',
          rx: '1',
        })
      );
      const topPct = Math.max(0.5, y - 3.6);
      const leftPct = Math.min(76, Math.max(0.5, x));
      labels.push(
        el(
          'div',
          {
            className: 'overlay-tag',
            style: { left: `${leftPct}%`, top: `${topPct}%`, color: hex, borderColor: `${hex}88` },
          },
          `${d.object} · ${pct(d.confidence)}`
        )
      );
    }
    return el('div', { className: 'overlay-layer' }, svg, ...labels);
  }

  function trackBBoxOverlayEl(tracks) {
    if (!Array.isArray(tracks) || tracks.length === 0) return null;
    const svg = svgEl('svg', { viewBox: '0 0 100 100', preserveAspectRatio: 'none', class: 'overlay-svg' });
    const labels = [];
    for (const t of tracks) {
      if (!t || !t.bbox) continue;
      const hex = objectMeta(t.objectType).hex;
      const x = clamp01(Number(t.bbox.x) || 0) * 100;
      const y = clamp01(Number(t.bbox.y) || 0) * 100;
      const w = clamp01(Number(t.bbox.w) || 0) * 100;
      const h = clamp01(Number(t.bbox.h) || 0) * 100;
      svg.appendChild(
        svgEl('rect', {
          x,
          y,
          width: w,
          height: h,
          fill: 'none',
          stroke: hex,
          'stroke-width': '1.5',
          'vector-effect': 'non-scaling-stroke',
          rx: '1',
        })
      );
      const topPct = Math.max(0.5, y - 3.6);
      const leftPct = Math.min(72, Math.max(0.5, x));
      labels.push(
        el(
          'div',
          {
            className: 'overlay-tag text-zinc-200',
            style: { left: `${leftPct}%`, top: `${topPct}%`, borderColor: `${hex}88` },
          },
          `${trackPrefix(t.objectType)}#${t.trackNum} · ${pct(t.confidence)}`
        )
      );
    }
    return el('div', { className: 'overlay-layer' }, svg, ...labels);
  }

  function snapshotFrameEl({ url, alt, emptyText = 'no snapshot available', zones, detections, tracks, extraNodes = [], bordered = true }) {
    const safeUrl = safeMediaUrl(url);
    const frame = el('div', { className: `scanlines video-frame${bordered ? ' video-frame--bordered' : ''}` });
    const emptyEl = el('div', { className: 'video-empty' }, emptyText);
    if (safeUrl) {
      const img = el('img', { src: safeUrl, alt: alt || 'camera frame', loading: 'lazy' });
      img.addEventListener('error', () => {
        if (img.parentNode === frame) {
          frame.replaceChild(emptyEl, img);
        }
      });
      frame.appendChild(img);
    } else {
      frame.appendChild(emptyEl);
    }
    const zOverlay = zonePolyOverlayEl(zones);
    if (zOverlay) frame.appendChild(zOverlay);
    const dOverlay = detectionOverlayEl(detections);
    if (dOverlay) frame.appendChild(dOverlay);
    const tOverlay = trackBBoxOverlayEl(tracks);
    if (tOverlay) frame.appendChild(tOverlay);
    for (const extra of extraNodes) {
      if (extra) frame.appendChild(extra);
    }
    return frame;
  }

  function trailSvgEl(trail, { color = '#10b981', tall = false, emptyHint = 'No movement trail recorded' } = {}) {
    if (!Array.isArray(trail) || trail.length === 0) {
      return el('div', { className: `trail-box trail-box--empty${tall ? ' trail-box--tall' : ''}` }, emptyHint);
    }
    const pts = trail.slice(-60);
    const polylinePts = pts
      .map((p) => `${(clamp01(Number(p.x) || 0) * 100).toFixed(2)},${(clamp01(Number(p.y) || 0) * 100).toFixed(2)}`)
      .join(' ');
    const last = pts[pts.length - 1];
    const svg = svgEl('svg', { viewBox: '0 0 100 100', preserveAspectRatio: 'none', class: 'overlay-svg' });
    svg.appendChild(
      svgEl('polyline', {
        points: polylinePts,
        fill: 'none',
        stroke: color,
        'stroke-width': '1.5',
        'stroke-opacity': '0.72',
        'vector-effect': 'non-scaling-stroke',
      })
    );
    pts.forEach((p, i) => {
      svg.appendChild(
        svgEl('circle', {
          cx: clamp01(Number(p.x) || 0) * 100,
          cy: clamp01(Number(p.y) || 0) * 100,
          r: '1.15',
          fill: color,
          'fill-opacity': (0.35 + (0.6 * i) / pts.length).toFixed(2),
        })
      );
    });
    const marker = el(
      'div',
      {
        className: 'trail-marker',
        style: {
          left: `${clamp01(Number(last.x) || 0) * 100}%`,
          top: `${clamp01(Number(last.y) || 0) * 100}%`,
        },
      },
      el('span', { className: 'trail-marker-ring animate-ping', style: { backgroundColor: color } }),
      el('span', { className: 'trail-marker-core', style: { backgroundColor: color } })
    );
    return el(
      'div',
      { className: `trail-box soc-grid-bg${tall ? ' trail-box--tall' : ''}` },
      svg,
      marker,
      el('div', { className: 'trail-count' }, `trail · ${pts.length} pts`)
    );
  }

  function sparklineSvgEl(values, color) {
    const vals = Array.isArray(values) && values.length > 0 ? values : [0, 0];
    const max = Math.max(1, ...vals);
    const pts = vals
      .map((v, i) => `${((i / Math.max(1, vals.length - 1)) * 100).toFixed(2)},${(28 - ((Number(v) || 0) / max) * 26).toFixed(2)}`)
      .join(' ');
    return svgEl(
      'svg',
      { viewBox: '0 0 100 28', preserveAspectRatio: 'none', class: 'sparkline-svg' },
      svgEl('polyline', {
        points: pts,
        fill: 'none',
        stroke: color,
        'stroke-width': '1.5',
        'vector-effect': 'non-scaling-stroke',
      }),
      svgEl('polyline', {
        points: `0,28 ${pts} 100,28`,
        fill: color,
        'fill-opacity': '0.12',
        stroke: 'none',
      })
    );
  }

  function stackedHourlyChartEl(hourly) {
    const data = Array.isArray(hourly) ? hourly.map((h) => ({ ...h, label: hourLabel(h.hour) })) : [];
    const max = Math.max(4, ...data.map((d) => Number(d.count) || 0));

    const plot = el('div', { className: 'hourly-plot' });
    for (const frac of [0.25, 0.5, 0.75, 1]) {
      plot.appendChild(
        el(
          'div',
          { className: 'hourly-gridline', style: { bottom: `${frac * 100}%` } },
          el('span', { className: 'hourly-gridlabel' }, String(Math.round(max * frac)))
        )
      );
    }

    const barsWrap = el('div', { className: 'hourly-bars' });
    const xlabels = el('div', { className: 'hourly-xlabels' });

    data.forEach((h, i) => {
      const totalCount = Number(h.count) || 0;
      const stack = el('div', {
        className: 'hourly-stack',
        style: { height: `${Math.max(2, (totalCount / max) * 100)}%` },
      });
      for (const s of SEVERITY_STACK_ORDER) {
        const v = Number(h[s]) || 0;
        if (v <= 0) continue;
        stack.appendChild(
          el('div', {
            className: 'hourly-seg',
            style: {
              height: `${(v / Math.max(1, totalCount)) * 100}%`,
              backgroundColor: SEVERITY_META[s].hex,
            },
          })
        );
      }

      const tooltip = el(
        'div',
        { className: 'hourly-tooltip' },
        el('div', { className: 'text-zinc-200', style: { fontWeight: '600', marginBottom: '4px' } }, `${h.label} UTC`),
        ...SEVERITY_ORDER.map((s) =>
          el(
            'div',
            { className: 'row text-zinc-400', style: { gap: '6px' } },
            el('span', { className: 'badge-dot', style: { backgroundColor: SEVERITY_META[s].hex } }),
            s,
            el('span', { className: 'ml-auto text-zinc-200' }, String(Number(h[s]) || 0))
          )
        ),
        el('div', { className: 'text-zinc-300', style: { marginTop: '4px', paddingTop: '4px', borderTop: '1px solid var(--zinc-800)' } }, `total ${totalCount}`)
      );

      barsWrap.appendChild(el('div', { className: 'hourly-col' }, stack, tooltip));
      xlabels.appendChild(el('span', { className: 'hourly-xlabel' }, i % 4 === 0 ? h.label : ''));
    });

    plot.appendChild(barsWrap);
    return el('div', { className: 'hourly-chart' }, plot, xlabels);
  }

  function donutChartEl(severity24h, total) {
    const R = 40;
    const C = 2 * Math.PI * R;
    const svg = svgEl('svg', { viewBox: '0 0 100 100', class: 'donut-svg' });
    svg.appendChild(
      svgEl('circle', {
        cx: '50',
        cy: '50',
        r: R,
        fill: 'none',
        stroke: '#27272a',
        'stroke-width': '14',
        'stroke-opacity': '0.5',
      })
    );

    const slices = SEVERITY_ORDER.map((s) => ({
      name: SEVERITY_META[s].label,
      value: Number(severity24h && severity24h[s]) || 0,
      fill: SEVERITY_META[s].hex,
    })).filter((d) => d.value > 0);

    let acc = 0;
    if (total > 0) {
      for (const d of slices) {
        const frac = d.value / total;
        const dash = `${Math.max(0.5, frac * C - 1.5)} ${C}`;
        svg.appendChild(
          svgEl('circle', {
            cx: '50',
            cy: '50',
            r: R,
            fill: 'none',
            stroke: d.fill,
            'stroke-width': '14',
            'stroke-dasharray': dash,
            'stroke-dashoffset': (-acc * C).toFixed(3),
            'stroke-linecap': 'butt',
          })
        );
        acc += frac;
      }
    }

    return el(
      'div',
      { className: 'donut-wrap' },
      svg,
      el(
        'div',
        { className: 'donut-center' },
        el('span', { className: 'mono tabular text-zinc-100', style: { fontSize: '24px', fontWeight: '700', lineHeight: '1.1' } }, String(total || 0)),
        el('span', { className: 'section-label', style: { fontSize: '9px' } }, 'events')
      )
    );
  }

  // ─── Toast System ───────────────────────────────────────────────────────

  const toastRoot = document.getElementById('toast-root');
  const MAX_VISIBLE_TOASTS = 4;
  const recentToastAt = new Map();
  const cameraLastStatus = new Map();
  const cameraToastAt = new Map();
  const CAMERA_TOAST_COOLDOWN_MS = 30000;

  function showToast(type, title, description) {
    if (!toastRoot) return;
    const now = Date.now();
    const dedupeKey = `${type}|${title}|${description || ''}`;
    const prevAt = recentToastAt.get(dedupeKey);
    if (prevAt && now - prevAt < 5000) return;
    recentToastAt.set(dedupeKey, now);
    if (recentToastAt.size > 64) {
      for (const [k, ts] of recentToastAt) {
        if (now - ts >= 10000) recentToastAt.delete(k);
      }
    }
    while (toastRoot.children.length >= MAX_VISIBLE_TOASTS && toastRoot.firstElementChild) {
      toastRoot.firstElementChild.remove();
    }
    const toast = el(
      'div',
      { className: `soc-toast soc-toast--${type}` },
      el(
        'div',
        { className: 'flex-1' },
        el('div', { className: 'soc-toast-title' }, title),
        description ? el('div', { className: 'soc-toast-desc' }, description) : null
      ),
      el(
        'button',
        {
          type: 'button',
          className: 'icon-btn',
          'aria-label': 'Dismiss notification',
          onClick: () => toast.remove(),
        },
        iconSvg('x', 14)
      )
    );
    toastRoot.appendChild(toast);
    window.setTimeout(() => {
      toast.remove();
    }, type === 'error' ? 6000 : 4000);
  }

  // ─── API Client ─────────────────────────────────────────────────────────

  async function apiGet(url) {
    const res = await fetch(url, {
      method: 'GET',
      cache: 'no-store',
      credentials: 'same-origin',
      headers: { Accept: 'application/json' },
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) {
      throw new Error((data && data.error) || `GET ${url} → ${res.status}`);
    }
    return data;
  }

  async function apiSend(url, method, body) {
    const headers = { Accept: 'application/json' };
    if (method !== 'DELETE') {
      headers['Content-Type'] = 'application/json';
    }
    const res = await fetch(url, {
      method,
      credentials: 'same-origin',
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) {
      throw new Error((data && data.error) || `${method} ${url} → ${res.status}`);
    }
    return data;
  }

  // ─── Web Audio API Alert Chime (Zero External Audio Files) ──────────────

  let audioCtx = null;

  function ensureAudioContext() {
    if (audioCtx) {
      if (audioCtx.state === 'suspended' && typeof audioCtx.resume === 'function') {
        audioCtx.resume().catch(() => {});
      }
      return audioCtx;
    }
    const Ctor = window.AudioContext || window.webkitAudioContext;
    if (typeof Ctor !== 'function') return null;
    try {
      audioCtx = new Ctor();
      if (audioCtx.state === 'suspended' && typeof audioCtx.resume === 'function') {
        audioCtx.resume().catch(() => {});
      }
      return audioCtx;
    } catch {
      return null;
    }
  }

  function playCriticalAlertChime(isTest = false) {
    if (!isTest && !state.audioAlertsEnabled) return;
    const ctx = ensureAudioContext();
    if (!ctx) return;
    try {
      const now = ctx.currentTime;
      const peakGain = isTest ? 0.06 : 0.12;
      const tones = [
        { freq: 880, start: 0, dur: 0.14 },
        { freq: 1174.66, start: 0.13, dur: 0.2 },
      ];
      for (const tone of tones) {
        const osc = ctx.createOscillator();
        const gain = ctx.createGain();
        osc.type = 'sine';
        osc.frequency.setValueAtTime(tone.freq, now + tone.start);
        gain.gain.setValueAtTime(0.0001, now + tone.start);
        gain.gain.linearRampToValueAtTime(peakGain, now + tone.start + 0.015);
        gain.gain.exponentialRampToValueAtTime(0.0001, now + tone.start + tone.dur);
        osc.connect(gain);
        gain.connect(ctx.destination);
        osc.start(now + tone.start);
        osc.stop(now + tone.start + tone.dur + 0.01);
      }
    } catch {
      // Ignore Web Audio failures in headless/restricted environments
    }
  }

  // ─── Global Application State ───────────────────────────────────────────

  const state = {
    activeTab: 'dashboard',
    audioAlertsEnabled: false,
    sse: {
      status: 'connecting', // 'connecting' | 'connected' | 'disconnected'
      source: null,
      retryDelayMs: 1500,
      retryTimer: null,
      refreshTimer: null,
      pendingScopes: new Set(),
    },
    dashboard: null,
    dashboardError: null,
    cameras: [],
    camerasLoaded: false,
    events: { total: 0, limit: EVENTS_LIMIT, offset: 0, statusCounts: {}, items: [] },
    eventsLoaded: false,
    eventsLoading: false,
    eventFilters: { severity: 'all', status: 'all', cameraId: 'all', q: '' },
    eventsOffset: 0,
    tracksStatus: 'active',
    tracks: { total: 0, items: [] },
    tracksLoaded: false,
    rules: [],
    rulesLoaded: false,
    models: { models: [], exportPipeline: [] },
    modelsLoaded: false,
    architecture: null,
    architectureLoaded: false,
    architectureError: null,
    webhooks: [],
    webhooksLoaded: false,
    audit: { total: 0, limit: AUDIT_LIMIT, offset: 0, items: [] },
    auditLoaded: false,
    auditLoading: false,
    auditFilters: { resourceType: 'all', actor: '' },
    auditOffset: 0,
    lastPruneReport: null,
    activeModal: null, // { type: 'event'|'camera'|'track'|'register-camera'|'register-model'|'rule-form'|'webhook-form'|'shortcuts', ... }
    modalData: null,
    modalLoading: false,
    modalError: null,
    confirmOpen: false,
  };

  const inFlight = new Set();
  const reqTokens = { events: 0, tracks: 0, audit: 0, modal: 0 };

  // DOM References
  const mainEl = document.getElementById('main-content');
  const modalRoot = document.getElementById('modal-root');
  const confirmRoot = document.getElementById('confirm-root');
  const clockTimeEl = document.getElementById('utc-clock-time');
  const clockDateEl = document.getElementById('utc-clock-date');
  const ingestPillEl = document.getElementById('ingest-status-pill');
  const ingestDotEl = document.getElementById('ingest-status-dot');
  const ingestTextEl = document.getElementById('ingest-status-text');
  const activeModelChipEl = document.getElementById('active-model-chip');
  const activeModelIdEl = document.getElementById('active-model-id');
  const activeModelTierEl = document.getElementById('active-model-tier');
  const audioAlertBtn = document.getElementById('audio-alert-btn');
  const shortcutsHelpBtn = document.getElementById('shortcuts-help-btn');
  const alarmBellBtn = document.getElementById('alarm-bell-btn');
  const alarmBellIcon = document.getElementById('alarm-bell-icon');
  const alarmBellCount = document.getElementById('alarm-bell-count');
  const footerOnlineEl = document.getElementById('footer-cameras-online');
  const footerTotalEl = document.getElementById('footer-cameras-total');
  const footerEventsEl = document.getElementById('footer-events-24h');
  const footerServerStatusEl = document.getElementById('footer-server-status');
  const tabButtons = Array.from(document.querySelectorAll('.soc-tab-btn'));

  // Persistent DOM handles for Events & Ops tabs so polling/SSE never disrupts input focus
  let eventsRefs = null;
  let eventsSearchTimer = null;
  let opsRefs = null;
  let auditSearchTimer = null;

  // Persistent DOM handles for live-updating Detail modals
  let modalLiveRefs = null;

  // ─── Header & Footer Sync ───────────────────────────────────────────────

  function updateClock() {
    const now = new Date();
    if (clockTimeEl) clockTimeEl.textContent = utcClock(now);
    if (clockDateEl) clockDateEl.textContent = `${utcDate(now)} UTC`;
  }

  function updateAudioButton() {
    if (!audioAlertBtn) return;
    const enabled = Boolean(state.audioAlertsEnabled);
    audioAlertBtn.classList.toggle('is-active', enabled);
    audioAlertBtn.setAttribute('aria-pressed', enabled ? 'true' : 'false');
    audioAlertBtn.title = enabled
      ? 'Audio alerts enabled — click to mute critical event chime'
      : 'Audio alerts muted — click to enable chime on critical events';
    audioAlertBtn.setAttribute('aria-label', enabled ? 'Mute critical alert audio chime' : 'Enable critical alert audio chime');
    audioAlertBtn.replaceChildren(iconSvg(enabled ? 'volume2' : 'volumeX', 16));
  }

  function toggleAudioAlerts() {
    state.audioAlertsEnabled = !state.audioAlertsEnabled;
    updateAudioButton();
    if (state.audioAlertsEnabled) {
      ensureAudioContext();
      playCriticalAlertChime(true);
      showToast('success', 'Audio alerts enabled', 'A chime will sound when critical events arrive over SSE.');
    } else {
      showToast('info', 'Audio alerts muted');
    }
  }

  function updateShellChrome() {
    const d = state.dashboard;
    const online = d ? Number(d.cameras.online) || 0 : 0;
    const total = d ? Number(d.cameras.total) || 0 : 0;
    const events24h = d ? Number(d.events.last24h) || 0 : 0;
    const openCritical = d && d.events && d.events.openBySeverity ? Number(d.events.openBySeverity.critical) || 0 : 0;
    const sseConnected = state.sse.status === 'connected';

    if (ingestPillEl && ingestDotEl && ingestTextEl) {
      if (state.dashboardError) {
        ingestPillEl.className = 'soc-status-pill soc-status-pill--error';
        ingestDotEl.className = 'soc-dot soc-dot--red';
        ingestTextEl.textContent = 'INGEST LINK DEGRADED';
      } else if (sseConnected) {
        ingestPillEl.className = 'soc-status-pill soc-status-pill--live';
        ingestDotEl.className = 'soc-dot soc-dot--emerald animate-soc-dot';
        ingestTextEl.textContent = `SSE LIVE · ${online}/${total} CAMERAS ONLINE`;
      } else {
        ingestPillEl.className = 'soc-status-pill soc-status-pill--warn';
        ingestDotEl.className = 'soc-dot soc-dot--amber';
        ingestTextEl.textContent = `POLLING · ${online}/${total} CAMERAS ONLINE`;
      }
    }

    if (activeModelChipEl && activeModelIdEl && activeModelTierEl) {
      if (d && d.activeModel) {
        activeModelChipEl.hidden = false;
        activeModelIdEl.textContent = d.activeModel.id;
        activeModelTierEl.textContent = d.activeModel.tier;
      } else {
        activeModelChipEl.hidden = true;
      }
    }

    if (alarmBellBtn && alarmBellIcon && alarmBellCount) {
      const hasCritical = openCritical > 0;
      alarmBellBtn.className = `soc-bell-btn${hasCritical ? ' is-critical animate-critical-pulse' : ''}`;
      alarmBellIcon.setAttribute('class', hasCritical ? 'animate-bell-shake' : '');
      alarmBellBtn.title = hasCritical
        ? `${openCritical} unacknowledged CRITICAL event${openCritical === 1 ? '' : 's'} — click to view`
        : 'No unacknowledged critical events';
      alarmBellCount.hidden = !hasCritical;
      alarmBellCount.textContent = String(openCritical);
    }

    updateAudioButton();

    if (footerOnlineEl) footerOnlineEl.textContent = String(online);
    if (footerTotalEl) footerTotalEl.textContent = String(total);
    if (footerEventsEl) footerEventsEl.textContent = String(events24h);
    if (footerServerStatusEl) {
      footerServerStatusEl.textContent = state.dashboardError
        ? 'connection issue'
        : sseConnected
          ? 'sse live'
          : 'polling fallback';
    }
  }

  // ─── Data Fetchers ──────────────────────────────────────────────────────

  async function fetchDashboard() {
    if (inFlight.has('dashboard')) return;
    inFlight.add('dashboard');
    try {
      const data = await apiGet('/api/dashboard');
      state.dashboard = data;
      state.dashboardError = null;
      updateShellChrome();
      if (state.activeTab === 'dashboard') {
        renderDashboardTab();
      }
    } catch (err) {
      state.dashboardError = err.message;
      updateShellChrome();
      if (state.activeTab === 'dashboard' && !state.dashboard) {
        renderDashboardTab();
      }
    } finally {
      inFlight.delete('dashboard');
    }
  }

  async function fetchCameras() {
    if (inFlight.has('cameras')) return;
    inFlight.add('cameras');
    try {
      const data = await apiGet('/api/cameras');
      state.cameras = Array.isArray(data.cameras) ? data.cameras : [];
      state.camerasLoaded = true;
      if (state.activeTab === 'cameras') {
        renderCamerasTab();
      } else if (state.activeTab === 'events' && eventsRefs) {
        populateEventsCameraFilter();
      }
    } catch (err) {
      if (state.activeTab === 'cameras' && !state.camerasLoaded) {
        showToast('error', 'Failed to load cameras', err.message);
      }
    } finally {
      inFlight.delete('cameras');
    }
  }

  function buildEventsQuery() {
    const sp = new URLSearchParams();
    const f = state.eventFilters;
    if (f.severity && f.severity !== 'all') sp.set('severity', f.severity);
    if (f.status && f.status !== 'all') sp.set('status', f.status);
    if (f.cameraId && f.cameraId !== 'all') sp.set('cameraId', f.cameraId);
    if (f.q && f.q.trim()) sp.set('q', f.q.trim());
    sp.set('limit', String(EVENTS_LIMIT));
    sp.set('offset', String(state.eventsOffset));
    return sp.toString();
  }

  async function fetchEvents(force = false) {
    if (!force && inFlight.has('events')) return;
    inFlight.add('events');
    const token = ++reqTokens.events;
    state.eventsLoading = !state.eventsLoaded;
    try {
      const data = await apiGet(`/api/events?${buildEventsQuery()}`);
      if (token !== reqTokens.events) return;
      state.events = {
        total: Number(data.total) || 0,
        limit: Number(data.limit) || EVENTS_LIMIT,
        offset: Number(data.offset) || 0,
        statusCounts: data.statusCounts || {},
        items: Array.isArray(data.items) ? data.items : [],
      };
      state.eventsLoaded = true;
      state.eventsLoading = false;
      if (state.activeTab === 'events') {
        renderEventsResults();
      }
    } catch (err) {
      if (token !== reqTokens.events) return;
      state.eventsLoading = false;
      if (state.activeTab === 'events' && !state.eventsLoaded) {
        showToast('error', 'Failed to load events', err.message);
      }
    } finally {
      inFlight.delete('events');
    }
  }

  async function fetchTracks(force = false) {
    if (!force && inFlight.has('tracks')) return;
    inFlight.add('tracks');
    const token = ++reqTokens.tracks;
    try {
      const url = `/api/tracks?status=${encodeURIComponent(state.tracksStatus)}&limit=${TRACKS_LIMIT}`;
      const data = await apiGet(url);
      if (token !== reqTokens.tracks) return;
      state.tracks = {
        total: Number(data.total) || 0,
        items: Array.isArray(data.items) ? data.items : [],
      };
      state.tracksLoaded = true;
      if (state.activeTab === 'tracks') {
        renderTracksTab();
      }
    } catch (err) {
      if (token !== reqTokens.tracks) return;
      if (state.activeTab === 'tracks' && !state.tracksLoaded) {
        showToast('error', 'Failed to load tracks', err.message);
      }
    } finally {
      inFlight.delete('tracks');
    }
  }

  async function fetchRules() {
    if (inFlight.has('rules')) return;
    inFlight.add('rules');
    try {
      const data = await apiGet('/api/rules');
      state.rules = Array.isArray(data.rules) ? data.rules : [];
      state.rulesLoaded = true;
      if (state.activeTab === 'rules') {
        renderRulesTab();
      }
    } catch (err) {
      if (state.activeTab === 'rules' && !state.rulesLoaded) {
        showToast('error', 'Failed to load rules', err.message);
      }
    } finally {
      inFlight.delete('rules');
    }
  }

  async function fetchModels() {
    if (inFlight.has('models')) return;
    inFlight.add('models');
    try {
      const data = await apiGet('/api/models');
      state.models = {
        models: Array.isArray(data.models) ? data.models : [],
        exportPipeline: Array.isArray(data.exportPipeline) ? data.exportPipeline : [],
      };
      state.modelsLoaded = true;
      if (state.activeTab === 'models') {
        renderModelsTab();
      }
    } catch (err) {
      if (state.activeTab === 'models' && !state.modelsLoaded) {
        showToast('error', 'Failed to load models', err.message);
      }
    } finally {
      inFlight.delete('models');
    }
  }

  async function fetchArchitecture(force = false) {
    if (!force && state.architectureLoaded) return;
    if (inFlight.has('architecture')) return;
    inFlight.add('architecture');
    try {
      const data = await apiGet('/api/architecture');
      state.architecture = data;
      state.architectureLoaded = true;
      state.architectureError = null;
      if (state.activeTab === 'architecture') {
        renderArchitectureTab();
      }
    } catch (err) {
      state.architectureError = err.message;
      if (state.activeTab === 'architecture') {
        renderArchitectureTab();
      }
    } finally {
      inFlight.delete('architecture');
    }
  }

  async function fetchActiveModalData(isPoll = false) {
    const m = state.activeModal;
    if (!m) return;
    if (m.type !== 'event' && m.type !== 'camera' && m.type !== 'track') return;
    if (isPoll && inFlight.has('modal')) return;
    inFlight.add('modal');
    const token = ++reqTokens.modal;
    try {
      let url = '';
      if (m.type === 'event') url = `/api/events/${encodeURIComponent(m.id)}`;
      else if (m.type === 'camera') url = `/api/cameras/${encodeURIComponent(m.id)}`;
      else if (m.type === 'track') url = `/api/tracks/${encodeURIComponent(m.id)}`;
      const data = await apiGet(url);
      if (token !== reqTokens.modal || !state.activeModal || state.activeModal.type !== m.type || state.activeModal.id !== m.id) {
        return;
      }
      state.modalData = data;
      state.modalLoading = false;
      state.modalError = null;
      updateLiveModal();
    } catch (err) {
      if (token !== reqTokens.modal) return;
      state.modalLoading = false;
      if (!isPoll) {
        state.modalError = err.message;
        renderModalShell();
      }
    } finally {
      inFlight.delete('modal');
    }
  }

  async function fetchWebhooks() {
    if (inFlight.has('webhooks')) return;
    inFlight.add('webhooks');
    try {
      const data = await apiGet('/api/webhooks');
      state.webhooks = Array.isArray(data.webhooks) ? data.webhooks : [];
      state.webhooksLoaded = true;
      if (state.activeTab === 'ops' && opsRefs) {
        renderWebhooksSection();
      }
    } catch (err) {
      if (state.activeTab === 'ops' && !state.webhooksLoaded) {
        showToast('error', 'Failed to load webhooks', err.message);
      }
    } finally {
      inFlight.delete('webhooks');
    }
  }

  function buildAuditQuery() {
    const sp = new URLSearchParams();
    sp.set('limit', String(AUDIT_LIMIT));
    sp.set('offset', String(state.auditOffset));
    const f = state.auditFilters;
    if (f.resourceType && f.resourceType !== 'all') sp.set('resourceType', f.resourceType);
    if (f.actor && f.actor.trim()) sp.set('actor', f.actor.trim());
    return sp.toString();
  }

  async function fetchAuditLogs(force = false) {
    if (!force && inFlight.has('audit')) return;
    inFlight.add('audit');
    const token = ++reqTokens.audit;
    state.auditLoading = !state.auditLoaded;
    try {
      const data = await apiGet(`/api/audit?${buildAuditQuery()}`);
      if (token !== reqTokens.audit) return;
      state.audit = {
        total: Number(data.total) || 0,
        limit: Number(data.limit) || AUDIT_LIMIT,
        offset: Number(data.offset) || 0,
        items: Array.isArray(data.items) ? data.items : [],
      };
      state.auditLoaded = true;
      state.auditLoading = false;
      if (state.activeTab === 'ops' && opsRefs) {
        renderAuditResults();
      }
    } catch (err) {
      if (token !== reqTokens.audit) return;
      state.auditLoading = false;
      if (state.activeTab === 'ops' && !state.auditLoaded) {
        showToast('error', 'Failed to load audit log', err.message);
      }
    } finally {
      inFlight.delete('audit');
    }
  }

  // ─── Real-Time SSE Live Transport (GET /api/stream) ─────────────────────

  function parseSseData(raw) {
    if (!raw || typeof raw !== 'string') return null;
    try {
      const parsed = JSON.parse(raw);
      if (parsed && typeof parsed === 'object' && typeof parsed.type === 'string' && parsed.data !== undefined) {
        return { envelopeType: parsed.type, payload: parsed.data };
      }
      return { envelopeType: null, payload: parsed };
    } catch {
      return null;
    }
  }

  function flushSseRefresh() {
    state.sse.refreshTimer = null;
    const scopes = new Set(state.sse.pendingScopes);
    state.sse.pendingScopes.clear();
    if (document.hidden || scopes.size === 0) return;

    if (scopes.has('dashboard')) fetchDashboard();
    if (scopes.has('cameras') && state.activeTab === 'cameras') fetchCameras();
    if (scopes.has('events') && state.activeTab === 'events') fetchEvents(true);
    if (scopes.has('tracks') && state.activeTab === 'tracks') fetchTracks(true);
    if (scopes.has('rules') && state.activeTab === 'rules') fetchRules();
    if (scopes.has('models') && state.activeTab === 'models') fetchModels();
    if (scopes.has('webhooks') && state.activeTab === 'ops') fetchWebhooks();
    if (scopes.has('audit') && state.activeTab === 'ops') fetchAuditLogs(true);
    if (scopes.has('modal') && state.activeModal && ['event', 'camera', 'track'].includes(state.activeModal.type)) {
      fetchActiveModalData(true);
    }
  }

  function queueSseRefresh(scopes, delayMs = 200) {
    for (const s of scopes) state.sse.pendingScopes.add(s);
    if (state.sse.refreshTimer !== null) return;
    state.sse.refreshTimer = window.setTimeout(flushSseRefresh, delayMs);
  }

  function handleSseEvent(eventType, data) {
    if (eventType === 'event_created') {
      const sev = severityOf(data && data.severity);
      const labelId = (data && data.id) || 'new event';
      const detail = data && data.summary ? `${data.cameraId ? `${data.cameraId} — ` : ''}${data.summary}` : undefined;
      if (sev === 'critical') {
        playCriticalAlertChime(false);
        showToast('error', `CRITICAL · ${labelId}`, detail);
      } else if (sev === 'high') {
        showToast('success', `HIGH · ${labelId}`, detail);
      } else {
        showToast('info', `Event · ${labelId}`, detail);
      }
      queueSseRefresh(['dashboard', 'events', 'tracks', 'modal'], 200);
    } else if (eventType === 'event_updated') {
      // Evidence attachment and operator actions emit event_updated; refresh silently to avoid duplicate toasts.
      queueSseRefresh(['dashboard', 'events', 'modal'], 250);
    } else if (eventType === 'camera_updated') {
      const camId = data && data.id;
      const nextStatus = data && data.status;
      let prevStatus = camId ? cameraLastStatus.get(camId) : undefined;
      let foundInList = false;
      if (camId && Array.isArray(state.cameras)) {
        const idx = state.cameras.findIndex((c) => c.id === camId);
        if (idx >= 0) {
          foundInList = true;
          if (!prevStatus) prevStatus = state.cameras[idx].status;
          state.cameras[idx] = { ...state.cameras[idx], ...data };
          if (state.activeTab === 'cameras') renderCamerasTab();
        }
      }
      if (!prevStatus && camId && state.dashboard && state.dashboard.cameras && Array.isArray(state.dashboard.cameras.list)) {
        const dashCam = state.dashboard.cameras.list.find((c) => c.id === camId);
        if (dashCam) prevStatus = dashCam.status;
      }
      if (camId && nextStatus) {
        cameraLastStatus.set(camId, nextStatus);
      }
      const statusChanged = Boolean(prevStatus && nextStatus && nextStatus !== prevStatus);
      // Only notify on actual camera health transitions, rate-limited per camera to prevent flapping floods.
      if (camId && statusChanged) {
        const now = Date.now();
        const lastToast = cameraToastAt.get(camId) || 0;
        if (now - lastToast >= CAMERA_TOAST_COOLDOWN_MS) {
          cameraToastAt.set(camId, now);
          const toastKind = nextStatus === 'offline' ? 'error' : nextStatus === 'online' ? 'success' : 'info';
          showToast(toastKind, `Camera ${camId}`, `Status: ${prevStatus} → ${nextStatus}`);
        }
      }
      const scopes = ['dashboard'];
      if (!foundInList || statusChanged) scopes.push('cameras');
      if (state.modal && state.modal.type === 'camera' && state.modal.id === camId) scopes.push('modal');
      queueSseRefresh(scopes, statusChanged ? 250 : 1500);
    } else if (eventType === 'track_batch') {
      queueSseRefresh(['dashboard', 'tracks', 'modal'], 1000);
    } else if (eventType === 'rule_changed') {
      queueSseRefresh(['rules', 'dashboard'], 250);
    } else if (eventType === 'model_changed') {
      queueSseRefresh(['models', 'dashboard'], 250);
    } else if (eventType === 'audit_recorded') {
      queueSseRefresh(['audit', 'webhooks'], 400);
    } else if (eventType === 'system_log_added') {
      queueSseRefresh(['dashboard'], 500);
    } else if (eventType === 'lagged') {
      queueSseRefresh(['dashboard', 'cameras', 'events', 'tracks', 'rules', 'models', 'webhooks', 'audit', 'modal'], 250);
    }
  }

  function scheduleSseReconnect() {
    if (state.sse.retryTimer !== null) return;
    const base = state.sse.retryDelayMs;
    const jitter = Math.floor(Math.random() * 400);
    state.sse.retryDelayMs = Math.min(30000, Math.round(state.sse.retryDelayMs * 1.8));
    state.sse.retryTimer = window.setTimeout(() => {
      state.sse.retryTimer = null;
      if (!document.hidden) {
        connectSse();
      }
    }, base + jitter);
  }

  function disconnectSse() {
    if (state.sse.retryTimer !== null) {
      window.clearTimeout(state.sse.retryTimer);
      state.sse.retryTimer = null;
    }
    if (state.sse.source) {
      try {
        state.sse.source.close();
      } catch {
        // Ignore close errors
      }
      state.sse.source = null;
    }
  }

  function connectSse() {
    if (typeof window.EventSource !== 'function') {
      state.sse.status = 'disconnected';
      updateShellChrome();
      return;
    }
    disconnectSse();
    state.sse.status = 'connecting';
    let es;
    try {
      es = new window.EventSource('/api/stream');
    } catch {
      state.sse.status = 'disconnected';
      updateShellChrome();
      scheduleSseReconnect();
      return;
    }
    state.sse.source = es;

    es.addEventListener('open', () => {
      if (state.sse.source !== es) return;
      state.sse.status = 'connected';
      state.sse.retryDelayMs = 1500;
      updateShellChrome();
      if (state.activeTab === 'dashboard' && state.dashboard) renderDashboardTab();
      else if (state.activeTab === 'tracks' && state.tracksLoaded) renderTracksTab();
    });

    es.addEventListener('error', () => {
      if (state.sse.source !== es) return;
      try {
        es.close();
      } catch {
        // Ignore close errors
      }
      state.sse.source = null;
      state.sse.status = 'disconnected';
      updateShellChrome();
      if (state.activeTab === 'dashboard' && state.dashboard) renderDashboardTab();
      else if (state.activeTab === 'tracks' && state.tracksLoaded) renderTracksTab();
      scheduleSseReconnect();
    });

    const namedEvents = [
      'event_created',
      'event_updated',
      'camera_updated',
      'track_batch',
      'rule_changed',
      'model_changed',
      'audit_recorded',
      'system_log_added',
      'lagged',
    ];
    for (const evtName of namedEvents) {
      es.addEventListener(evtName, (ev) => {
        if (state.sse.source !== es) return;
        const parsed = parseSseData(ev.data);
        handleSseEvent(evtName, parsed ? parsed.payload : null);
      });
    }

    es.addEventListener('message', (ev) => {
      if (state.sse.source !== es) return;
      const parsed = parseSseData(ev.data);
      if (parsed && parsed.envelopeType) {
        handleSseEvent(parsed.envelopeType, parsed.payload);
      }
    });
  }

  async function refreshRelevantAfterMutation() {
    const jobs = [fetchDashboard()];
    if (state.activeTab === 'cameras') jobs.push(fetchCameras());
    if (state.activeTab === 'events') jobs.push(fetchEvents(true));
    if (state.activeTab === 'tracks') jobs.push(fetchTracks(true));
    if (state.activeTab === 'rules') jobs.push(fetchRules());
    if (state.activeTab === 'models') jobs.push(fetchModels());
    if (state.activeTab === 'ops') {
      jobs.push(fetchWebhooks());
      jobs.push(fetchAuditLogs(true));
    }
    if (state.activeModal && ['event', 'camera', 'track'].includes(state.activeModal.type)) {
      jobs.push(fetchActiveModalData(false));
    }
    await Promise.allSettled(jobs);
  }

  // ─── Navigation ─────────────────────────────────────────────────────────

  function setActiveTab(tab) {
    state.activeTab = tab;
    eventsRefs = null;
    opsRefs = null;
    for (const btn of tabButtons) {
      const isAct = btn.dataset.tab === tab;
      btn.classList.toggle('is-active', isAct);
      btn.setAttribute('aria-selected', isAct ? 'true' : 'false');
    }
    renderCurrentTab();
    if (tab === 'dashboard') fetchDashboard();
    else if (tab === 'cameras') fetchCameras();
    else if (tab === 'events') {
      fetchCameras();
      fetchEvents(true);
    } else if (tab === 'tracks') fetchTracks(true);
    else if (tab === 'rules') fetchRules();
    else if (tab === 'models') fetchModels();
    else if (tab === 'architecture') fetchArchitecture(false);
    else if (tab === 'ops') {
      fetchWebhooks();
      fetchAuditLogs(true);
    }
  }

  function renderCurrentTab() {
    switch (state.activeTab) {
      case 'dashboard': renderDashboardTab(); break;
      case 'cameras': renderCamerasTab(); break;
      case 'events': mountEventsTab(); break;
      case 'tracks': renderTracksTab(); break;
      case 'rules': renderRulesTab(); break;
      case 'models': renderModelsTab(); break;
      case 'architecture': renderArchitectureTab(); break;
      case 'ops': mountOpsTab(); break;
      default: renderDashboardTab(); break;
    }
  }

  function jumpToCriticalEvents() {
    state.eventFilters.severity = 'critical';
    state.eventFilters.status = 'open';
    state.eventsOffset = 0;
    setActiveTab('events');
  }

  function jumpToCamera(cameraId) {
    setActiveTab('cameras');
    openCameraModal(cameraId);
  }

  // ─── Tab 1: Dashboard ───────────────────────────────────────────────────

  async function runQuickEventAction(eventId, status, btn) {
    if (btn) btn.disabled = true;
    try {
      await apiSend(`/api/events/${encodeURIComponent(eventId)}`, 'PATCH', { status });
      showToast('success', `${eventId} → ${status}`);
      await refreshRelevantAfterMutation();
    } catch (err) {
      showToast('error', 'Action failed', err.message);
      if (btn) btn.disabled = false;
    }
  }

  function renderDashboardTab() {
    const d = state.dashboard;
    if (!d) {
      clear(mainEl);
      if (state.dashboardError) {
        mainEl.appendChild(
          emptyStateEl('alertTriangle', 'Unable to reach SOC server', `${state.dashboardError} — retrying automatically every 3s.`)
        );
        return;
      }
      mainEl.appendChild(
        el(
          'div',
          { className: 'stack-md' },
          el('div', { className: 'kpi-grid' }, ...Array.from({ length: 5 }, () => el('div', { className: 'skeleton', style: { height: '112px' } }))),
          el('div', { className: 'charts-grid' }, el('div', { className: 'skeleton', style: { height: '260px' } }), el('div', { className: 'skeleton', style: { height: '260px' } }))
        )
      );
      return;
    }

    const openCritical = Number(d.events.openBySeverity && d.events.openBySeverity.critical) || 0;
    const openHigh = Number(d.events.openBySeverity && d.events.openBySeverity.high) || 0;
    const hourly = Array.isArray(d.events.hourly) ? d.events.hourly : [];
    const hourlyTotals = hourly.map((h) => Number(h.count) || 0);
    const openHighPriority = Array.isArray(d.events.openHighPriority) ? d.events.openHighPriority : [];
    const criticals = openHighPriority.filter((e) => e.severity === 'critical');
    const highs = openHighPriority.filter((e) => e.severity === 'high');
    const camMap = new Map();
    (d.cameras.list || []).forEach((c) => camMap.set(c.id, c));

    const root = el('div', { className: 'stack-md' });

    // KPI Row
    const kpiRow = el(
      'div',
      { className: 'kpi-grid' },
      el(
        'div',
        { className: 'kpi-card' },
        el('div', { className: 'kpi-accent kpi-accent--emerald' }),
        el('div', { className: 'section-label' }, 'Cameras Online'),
        el(
          'div',
          { className: 'kpi-value-row' },
          el('span', { className: 'kpi-value' }, String(d.cameras.online ?? 0)),
          el('span', { className: 'mono text-zinc-600', style: { fontSize: '18px' } }, `/${d.cameras.total ?? 0}`),
          el('span', { className: 'kpi-icon text-emerald-400' }, iconSvg('shieldCheck', 20))
        ),
        el(
          'div',
          { className: 'row-wrap', style: { marginTop: '8px', gap: '6px' } },
          badgeEl(`${d.cameras.degraded ?? 0} degraded`, 'badge--amber'),
          badgeEl(`${d.cameras.offline ?? 0} offline`, 'badge--red')
        )
      ),
      el(
        'div',
        { className: 'kpi-card' },
        el('div', { className: 'kpi-accent kpi-accent--teal' }),
        el('div', { className: 'section-label' }, 'Active Tracks'),
        el(
          'div',
          { className: 'kpi-value-row' },
          el('span', { className: 'kpi-value' }, String(d.tracks.active ?? 0)),
          el('span', { className: 'kpi-icon text-teal-400' }, iconSvg('person', 20))
        ),
        el('div', { className: 'kpi-sub' }, 'multi-frame confirmed objects under tracking')
      ),
      el(
        'div',
        { className: `kpi-card${openCritical > 0 ? ' kpi-card--alert' : ''}` },
        el('div', { className: 'kpi-accent kpi-accent--red' }),
        el('div', { className: 'section-label' }, 'Open Critical'),
        el(
          'div',
          { className: 'kpi-value-row' },
          el('span', { className: `kpi-value${openCritical > 0 ? ' text-red-400' : ''}` }, String(openCritical)),
          el('span', { className: `kpi-icon ${openCritical > 0 ? 'text-red-400' : 'text-zinc-600'}` }, iconSvg('siren', 20))
        ),
        el('div', { className: 'kpi-sub' }, openCritical > 0 ? 'immediate action required' : 'no critical alerts open')
      ),
      el(
        'div',
        { className: 'kpi-card' },
        el('div', { className: 'kpi-accent kpi-accent--amber' }),
        el('div', { className: 'section-label' }, 'Open High'),
        el(
          'div',
          { className: 'kpi-value-row' },
          el('span', { className: `kpi-value${openHigh > 0 ? ' text-amber-400' : ''}` }, String(openHigh)),
          el('span', { className: 'kpi-icon text-amber-400' }, iconSvg('activity', 20))
        ),
        el('div', { className: 'kpi-sub' }, 'high-severity events awaiting triage')
      ),
      el(
        'div',
        { className: 'kpi-card kpi-card--span2-mobile' },
        el('div', { className: 'kpi-accent kpi-accent--zinc' }),
        el('div', { className: 'section-label' }, 'Events · 24h'),
        el(
          'div',
          { className: 'kpi-value-row' },
          el('span', { className: 'kpi-value' }, String(d.events.last24h ?? 0)),
          el('span', { className: 'mono text-zinc-500', style: { fontSize: '12px' } }, `today ${d.events.today ?? 0}`)
        ),
        sparklineSvgEl(hourlyTotals, '#a1a1aa'),
        el('div', { className: 'mono text-zinc-500', style: { fontSize: '10px', marginTop: '4px' } }, `avg conf ${pct(d.events.avgConfidence, 1)}`)
      )
    );
    root.appendChild(kpiRow);

    // Critical Banner
    if (criticals.length > 0) {
      const remaining = Math.max(0, Math.max(openCritical, criticals.length) - 2);
      const banner = el(
        'div',
        { className: 'critical-banner animate-critical-pulse' },
        el(
          'div',
          { className: 'row-wrap' },
          iconSvg('siren', 16, 'text-red-400 animate-soc-dot'),
          el('span', { className: 'mono text-red-400', style: { fontSize: '12px', fontWeight: '700', letterSpacing: '0.22em' } }, 'CRITICAL EVENT'),
          el('span', { className: 'mono', style: { fontSize: '10px', color: 'rgba(248,113,113,0.75)' } }, 'requires immediate operator action')
        )
      );
      for (const e of criticals.slice(0, 2)) {
        const cam = camMap.get(e.cameraId);
        const ackBtn = el(
          'button',
          {
            type: 'button',
            className: 'btn btn-emerald',
            disabled: e.status !== 'open',
            onClick: () => runQuickEventAction(e.id, 'acknowledged', ackBtn),
          },
          'ACKNOWLEDGE'
        );
        const escBtn = el(
          'button',
          {
            type: 'button',
            className: 'btn btn-red',
            disabled: e.status !== 'open',
            onClick: () => runQuickEventAction(e.id, 'escalated', escBtn),
          },
          'ESCALATE'
        );
        banner.appendChild(
          el(
            'div',
            { className: 'critical-item' },
            el(
              'button',
              { type: 'button', className: 'critical-item-btn', onClick: () => openEventModal(e.id) },
              el(
                'div',
                { className: 'row-wrap' },
                el('span', { className: 'mono text-red-300', style: { fontSize: '14px', fontWeight: '600' } }, e.id),
                severityBadge(e.severity),
                el('span', { className: 'text-zinc-400', style: { fontSize: '11px', textTransform: 'uppercase', letterSpacing: '0.08em' } }, String(e.type || '').replace(/_/g, ' '))
              ),
              el('div', { className: 'text-zinc-200', style: { marginTop: '4px', fontSize: '13px' } }, e.summary),
              el(
                'div',
                { className: 'row-wrap', style: { marginTop: '8px', gap: '6px' } },
                el('span', { className: 'code-chip' }, `${e.cameraId}${cam ? ` · ${cam.location}` : ''}`),
                e.object ? badgeEl(e.object, 'badge--red') : null,
                el('span', { className: 'code-chip' }, `conf ${pct(e.confidence, 1)}`),
                e.personTrack !== null && e.personTrack !== undefined ? badgeEl(`person #${e.personTrack}`, 'badge--emerald') : null,
                el('span', { className: 'code-chip' }, `${e.framesConfirmed} frames`),
                el('span', { className: 'code-chip text-zinc-400' }, e.model),
                el('span', { className: 'mono text-zinc-500', style: { fontSize: '10px' } }, timeAgo(e.timestamp))
              )
            ),
            el('div', { className: 'row', style: { flexShrink: '0' } }, ackBtn, escBtn)
          )
        );
      }
      if (remaining > 0) {
        banner.appendChild(
          el(
            'button',
            {
              type: 'button',
              className: 'btn btn-ghost btn-xs',
              style: { alignSelf: 'flex-start', color: 'var(--red-300)', borderColor: 'rgba(239,68,68,0.35)' },
              onClick: jumpToCriticalEvents,
            },
            `+${remaining} more open critical event${remaining === 1 ? '' : 's'} in queue →`
          )
        );
      }
      root.appendChild(banner);
    }

    // High Priority Strip
    if (highs.length > 0) {
      const highBox = el(
        'div',
        { className: 'high-banner' },
        el('div', { className: 'mono text-amber-400', style: { fontSize: '10px', fontWeight: '700', letterSpacing: '0.2em', padding: '0 4px' } }, 'HIGH PRIORITY · OPEN'),
        ...highs.map((e) =>
          el(
            'button',
            { type: 'button', className: 'high-row', onClick: () => openEventModal(e.id) },
            iconSvg(eventIconName(e.type), 14, 'text-amber-400'),
            el('span', { className: 'mono text-zinc-500', style: { fontSize: '10px' } }, e.id),
            el('span', { className: 'flex-1 truncate text-zinc-200', style: { fontSize: '12px' } }, e.summary),
            el('span', { className: 'mono text-zinc-500 hide-sm', style: { fontSize: '10px' } }, e.cameraId),
            el('span', { className: 'mono text-zinc-600', style: { fontSize: '10px' } }, timeAgo(e.timestamp))
          )
        )
      );
      root.appendChild(highBox);
    }

    // Charts Row
    const chartsRow = el(
      'div',
      { className: 'charts-grid' },
      el(
        'div',
        { className: 'panel panel-pad panel-pad-lg' },
        el(
          'div',
          { className: 'row-between', style: { marginBottom: '12px' } },
          el('div', { className: 'section-label' }, 'Events per hour · last 24h · stacked by severity'),
          el(
            'div',
            { className: 'row-wrap mono', style: { fontSize: '9px', textTransform: 'uppercase', letterSpacing: '0.08em', gap: '10px' } },
            ...SEVERITY_ORDER.map((s) =>
              el(
                'span',
                { className: 'row text-zinc-500', style: { gap: '4px' } },
                el('span', { className: 'badge-dot', style: { backgroundColor: SEVERITY_META[s].hex } }),
                s
              )
            )
          )
        ),
        stackedHourlyChartEl(hourly)
      ),
      el(
        'div',
        { className: 'panel panel-pad panel-pad-lg' },
        el('div', { className: 'section-label', style: { marginBottom: '6px' } }, 'Severity distribution · 24h'),
        donutChartEl(d.events.severity24h || {}, Number(d.events.last24h) || 0),
        el(
          'div',
          { className: 'donut-legend' },
          ...SEVERITY_ORDER.map((s) =>
            el(
              'div',
              { className: 'row mono text-zinc-400', style: { fontSize: '10px', gap: '6px' } },
              el('span', { className: 'badge-dot', style: { backgroundColor: SEVERITY_META[s].hex } }),
              s,
              el('span', { className: 'ml-auto text-zinc-200' }, String(Number(d.events.severity24h && d.events.severity24h[s]) || 0))
            )
          )
        )
      )
    );
    root.appendChild(chartsRow);

    // Lower Grid: Live Event Feed + Right Column Stack
    const recentEvents = Array.isArray(d.events.recent) ? d.events.recent : [];
    const feedPanel = el(
      'div',
      { className: 'panel' },
      el(
        'div',
        { className: 'panel-header' },
        el('span', { className: 'soc-dot soc-dot--emerald animate-soc-dot' }),
        el('div', { className: 'section-label' }, 'Live event feed'),
        el(
          'span',
          { className: 'ml-auto mono text-zinc-500', style: { fontSize: '10px' } },
          `${recentEvents.length} recent · ${state.sse.status === 'connected' ? 'SSE live' : 'auto-refresh 3s'}`
        )
      ),
      el(
        'div',
        { className: 'feed-list soc-scroll' },
        recentEvents.length === 0
          ? emptyStateEl('siren', 'No events yet', 'Confirmed security events from live camera workers will appear here.')
          : recentEvents.map((e, idx) => {
              const sevMeta = SEVERITY_META[severityOf(e.severity)];
              const fresh = idx === 0 && isEventFresh(e.timestamp, 25);
              return el(
                'button',
                {
                  type: 'button',
                  className: `feed-item ${sevMeta.feed}`,
                  onClick: () => openEventModal(e.id),
                },
                iconSvg(eventIconName(e.type), 16, 'text-zinc-400'),
                el(
                  'div',
                  { className: 'flex-1' },
                  el(
                    'div',
                    { className: 'row' },
                    el('span', { className: 'flex-1 truncate text-zinc-200', style: { fontSize: '13px' } }, e.summary),
                    fresh ? el('span', { className: 'live-tag animate-soc-blink' }, 'LIVE') : null
                  ),
                  el(
                    'div',
                    { className: 'row-wrap mono text-zinc-500', style: { fontSize: '10px', marginTop: '2px', gap: '6px' } },
                    el('span', null, e.cameraId),
                    el('span', null, '·'),
                    el('span', null, e.zone || 'no zone'),
                    e.personTrack !== null && e.personTrack !== undefined
                      ? [el('span', null, '·'), el('span', { className: 'text-emerald-400' }, `P#${e.personTrack}`)]
                      : null
                  )
                ),
                el('div', { className: 'hide-sm' }, severityBadge(e.severity)),
                el(
                  'div',
                  { style: { width: '74px', flexShrink: '0', display: 'flex', flexDirection: 'column', alignItems: 'flex-end', gap: '4px' } },
                  el('span', { className: 'mono text-zinc-500', style: { fontSize: '10px' } }, timeAgo(e.timestamp)),
                  statusBadge(e.status)
                )
              );
            })
      )
    );

    const camerasList = Array.isArray(d.cameras.list) ? d.cameras.list : [];
    const camMiniPanel = el(
      'div',
      { className: 'panel panel-pad' },
      el(
        'div',
        { className: 'row-between', style: { marginBottom: '10px' } },
        el('div', { className: 'section-label' }, 'Cameras'),
        el('span', { className: 'mono text-zinc-500', style: { fontSize: '10px' } }, `${d.cameras.online ?? 0}/${d.cameras.total ?? 0} online`)
      ),
      camerasList.length === 0
        ? el(
            'div',
            { className: 'text-zinc-600', style: { padding: '16px 0', textAlign: 'center', fontSize: '12px' } },
            'no cameras registered'
          )
        : el(
            'div',
            { className: 'mini-cam-grid' },
            ...camerasList.map((c) => {
              const safeUrl = safeMediaUrl(c.snapshot);
              const telInline = formatTelemetryInline(c.telemetry);
              const tileTitle = telInline ? `${c.name} (${telInline})` : c.name;
              const tile = el('button', { type: 'button', className: 'mini-cam-tile scanlines', title: tileTitle, onClick: () => jumpToCamera(c.id) });
              const noSig = el('div', { className: 'video-empty', style: { fontSize: '9px' } }, 'NO SIGNAL');
              if (safeUrl) {
                const img = el('img', { src: safeUrl, alt: c.name, loading: 'lazy' });
                img.addEventListener('error', () => {
                  if (img.parentNode === tile) tile.replaceChild(noSig, img);
                });
                tile.appendChild(img);
              } else {
                tile.appendChild(noSig);
              }
              const dotCls = c.status === 'online' ? 'soc-dot--emerald animate-soc-dot' : c.status === 'degraded' ? 'soc-dot--amber' : 'soc-dot--red';
              tile.appendChild(el('span', { className: `soc-dot ${dotCls}`, style: { position: 'absolute', left: '5px', top: '5px', width: '6px', height: '6px' } }));
              tile.appendChild(el('span', { className: 'mini-cam-label truncate' }, c.id));
              return tile;
            })
          )
    );

    const activeTracksList = Array.isArray(d.tracks.list) ? d.tracks.list : [];
    const tracksMiniPanel = el(
      'div',
      { className: 'panel panel-pad' },
      el(
        'div',
        { className: 'row-between', style: { marginBottom: '10px' } },
        el('div', { className: 'section-label' }, 'Active tracks'),
        el('span', { className: 'mono text-zinc-500', style: { fontSize: '10px' } }, `${d.tracks.active ?? 0} live`)
      ),
      activeTracksList.length === 0
        ? el('div', { className: 'text-zinc-600', style: { padding: '16px 0', textAlign: 'center', fontSize: '12px' } }, 'no active tracks')
        : el(
            'div',
            { className: 'stack-sm' },
            ...activeTracksList.slice(0, 6).map((t) =>
              el(
                'button',
                {
                  type: 'button',
                  className: 'row',
                  style: { width: '100%', background: 'transparent', border: 'none', padding: '2px 0', textAlign: 'left' },
                  onClick: () => openTrackModal(t.id),
                },
                el('span', { className: 'mono text-zinc-300', style: { width: '50px', flexShrink: '0', fontSize: '11px' } }, `${trackPrefix(t.objectType)}#${t.trackNum}`),
                objectChip(t.objectType),
                el('div', { className: 'flex-1' }, confidenceBarEl(t.confidence, false)),
                el('span', { className: 'mono truncate text-zinc-500 hide-sm', style: { width: '78px', textAlign: 'right', fontSize: '10px' } }, t.currentZone || '—')
              )
            )
          )
    );

    const logs = Array.isArray(d.systemLogs) ? d.systemLogs : [];
    const logsPanel = el(
      'div',
      { className: 'panel panel-pad' },
      el(
        'div',
        { className: 'row-between', style: { marginBottom: '10px' } },
        el('div', { className: 'section-label' }, 'System log stream'),
        el('span', { className: 'mono text-zinc-600', style: { fontSize: '10px' } }, 'bounded ring buffer')
      ),
      logs.length === 0
        ? el('div', { className: 'text-zinc-600', style: { padding: '12px 0', textAlign: 'center', fontSize: '11px' } }, 'no system log entries')
        : el(
            'div',
            { className: 'log-stream soc-scroll' },
            ...logs.map((l) => {
              const lvl = String(l.level || 'info').toLowerCase();
              const lvlCls = lvl === 'error' ? 'text-red-400' : lvl === 'warn' ? 'text-amber-400' : 'text-zinc-500';
              const tsLabel = (() => {
                try {
                  return new Date(l.ts).toISOString().slice(11, 19);
                } catch {
                  return '--:--:--';
                }
              })();
              return el(
                'div',
                { className: 'log-row' },
                el('span', { className: 'text-zinc-600', style: { flexShrink: '0' } }, tsLabel),
                el('span', { className: lvlCls, style: { width: '36px', flexShrink: '0', fontWeight: '600' } }, lvl.toUpperCase()),
                el('span', { className: 'text-zinc-600', style: { flexShrink: '0' } }, String(l.component || '')),
                el('span', { className: 'flex-1 text-zinc-400' }, String(l.message || ''))
              );
            })
          )
    );

    root.appendChild(el('div', { className: 'lower-grid' }, feedPanel, el('div', { className: 'stack-md' }, camMiniPanel, tracksMiniPanel, logsPanel)));
    clear(mainEl);
    mainEl.appendChild(root);
  }

  // ─── Tab 2: Cameras ─────────────────────────────────────────────────────

  function renderCamerasTab() {
    const cams = state.cameras;
    const header = el(
      'div',
      { className: 'row-between' },
      el(
        'div',
        null,
        el('h2', { className: 'text-zinc-200', style: { margin: '0', fontSize: '14px', fontWeight: '600', letterSpacing: '0.03em' } }, 'Camera Layer'),
        el('p', { className: 'text-zinc-500', style: { margin: '2px 0 0', fontSize: '12px' } }, `${cams.length} feed${cams.length === 1 ? '' : 's'} · RTSP / ONVIF ingestion · tiered YOLO26 inference at the edge`)
      ),
      el(
        'button',
        { type: 'button', className: 'btn btn-emerald', onClick: openRegisterCameraModal },
        iconSvg('plus', 14),
        'REGISTER CAMERA'
      )
    );

    let body;
    if (!state.camerasLoaded) {
      body = el('div', { className: 'cameras-grid' }, ...Array.from({ length: 4 }, () => el('div', { className: 'skeleton', style: { height: '256px' } })));
    } else if (cams.length === 0) {
      body = emptyStateEl('cctv', 'No cameras registered', 'Use Register Camera to add an RTSP/ONVIF feed for live edge workers.');
    } else {
      body = el(
        'div',
        { className: 'cameras-grid' },
        ...cams.map((c) => {
          const tel = normalizeTelemetry(c.telemetry);
          const fpsLabel = tel && tel.fps !== null ? `${tel.fps.toFixed(1)} fps` : `${c.fps} fps`;
          const extras = [
            c.status === 'offline'
              ? el(
                  'div',
                  {
                    style: {
                      position: 'absolute',
                      inset: '0',
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'center',
                      background: 'rgba(0,0,0,0.6)',
                    },
                  },
                  el('span', { className: 'mono text-red-400', style: { fontSize: '12px', letterSpacing: '0.3em' } }, 'OFFLINE')
                )
              : null,
            el('div', { style: { position: 'absolute', left: '8px', top: '8px' } }, cameraStatusBadge(c.status)),
            el('div', { style: { position: 'absolute', right: '8px', top: '8px' } }, tierChip(c.modelTier)),
            el(
              'div',
              {
                className: 'row-between',
                style: {
                  position: 'absolute',
                  left: '0',
                  right: '0',
                  bottom: '0',
                  background: 'linear-gradient(to top, rgba(0,0,0,0.9), transparent)',
                  padding: '22px 10px 6px',
                },
              },
              el('span', { className: 'mono text-zinc-300', style: { fontSize: '10px' } }, c.id),
              el('span', { className: 'mono text-zinc-500', style: { fontSize: '9px' } }, fpsLabel)
            ),
          ];

          const zones = Array.isArray(c.zones) ? c.zones : [];
          return el(
            'button',
            { type: 'button', className: 'cam-card', onClick: () => openCameraModal(c.id) },
            snapshotFrameEl({ url: c.snapshot, alt: c.name, emptyText: 'NO SIGNAL', extraNodes: extras, bordered: false }),
            el(
              'div',
              { className: 'stack-sm', style: { padding: '14px', width: '100%' } },
              el('div', { className: 'truncate text-zinc-100', style: { fontSize: '14px', fontWeight: '500' } }, c.name),
              el('div', { className: 'row text-zinc-500', style: { fontSize: '12px', gap: '6px' } }, iconSvg('mapPin', 12), el('span', { className: 'truncate' }, c.location)),
              telemetryRowEl(c.telemetry),
              el(
                'div',
                { className: 'row-wrap', style: { gap: '4px' } },
                ...zones.slice(0, 3).map((z) => badgeEl(z.name, (ZONE_META[z.type] && ZONE_META[z.type].badge) || 'badge--zinc')),
                zones.length > 3 ? el('span', { className: 'mono text-zinc-600', style: { fontSize: '10px' } }, `+${zones.length - 3}`) : null
              ),
              el(
                'div',
                { className: 'row-between mono text-zinc-500', style: { fontSize: '10px', paddingTop: '8px', borderTop: '1px solid rgba(39,39,42,0.75)' } },
                el('span', null, `${c.resolution} · ${c.orientation}`),
                el('span', null, `hb ${timeAgo(c.lastHeartbeat)}`)
              )
            )
          );
        })
      );
    }

    clear(mainEl);
    mainEl.appendChild(el('div', { className: 'stack-md animate-fade-in' }, header, body));
  }

  // ─── Tab 3: Events ──────────────────────────────────────────────────────

  function buildEventsExportUrl(format) {
    const sp = new URLSearchParams();
    sp.set('format', format === 'json' ? 'json' : 'csv');
    const f = state.eventFilters;
    if (f.severity && f.severity !== 'all') sp.set('severity', f.severity);
    if (f.status && f.status !== 'all') sp.set('status', f.status);
    if (f.cameraId && f.cameraId !== 'all') sp.set('cameraId', f.cameraId);
    if (f.q && f.q.trim()) sp.set('q', f.q.trim());
    return `/api/events/export?${sp.toString()}`;
  }

  async function exportEvents(format, btn) {
    const fmt = format === 'json' ? 'json' : 'csv';
    const url = buildEventsExportUrl(fmt);
    if (btn) btn.disabled = true;
    try {
      const res = await fetch(url, {
        method: 'GET',
        cache: 'no-store',
        credentials: 'same-origin',
      });
      if (!res.ok) {
        const errData = await res.json().catch(() => ({}));
        throw new Error((errData && errData.error) || `Export failed (HTTP ${res.status})`);
      }
      const disp = res.headers && typeof res.headers.get === 'function' ? res.headers.get('content-disposition') : null;
      let filename = `soc-events-${utcDate(new Date())}.${fmt}`;
      if (disp) {
        const match = /filename="?([^";\r\n]+)"?/i.exec(disp);
        if (match && match[1] && SAFE_FILENAME_RE.test(match[1].trim())) {
          filename = match[1].trim();
        }
      }
      const blob = await res.blob();
      if (typeof URL !== 'undefined' && typeof URL.createObjectURL === 'function') {
        const objectUrl = URL.createObjectURL(blob);
        const link = el('a', { href: objectUrl, download: filename, style: { display: 'none' } });
        document.body.appendChild(link);
        link.click();
        link.remove();
        window.setTimeout(() => {
          try {
            URL.revokeObjectURL(objectUrl);
          } catch {
            // Ignore revoke failures
          }
        }, 1500);
      }
      showToast('success', `Exported ${fmt.toUpperCase()}`, filename);
    } catch (err) {
      showToast('error', `Export ${fmt.toUpperCase()} failed`, err.message);
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  function mountEventsTab() {
    const sevSelect = el(
      'select',
      {
        className: 'select select-sm',
        style: { width: '140px' },
        'aria-label': 'Filter by severity',
        onChange: (ev) => {
          state.eventFilters.severity = ev.target.value;
          state.eventsOffset = 0;
          fetchEvents(true);
        },
      },
      el('option', { value: 'all' }, 'all severities'),
      el('option', { value: 'critical' }, 'critical'),
      el('option', { value: 'high' }, 'high'),
      el('option', { value: 'suspicious' }, 'suspicious'),
      el('option', { value: 'info' }, 'info')
    );
    sevSelect.value = state.eventFilters.severity;

    const statusSelect = el(
      'select',
      {
        className: 'select select-sm',
        style: { width: '148px' },
        'aria-label': 'Filter by status',
        onChange: (ev) => {
          state.eventFilters.status = ev.target.value;
          state.eventsOffset = 0;
          fetchEvents(true);
        },
      },
      el('option', { value: 'all' }, 'all statuses'),
      el('option', { value: 'actionable' }, 'actionable'),
      el('option', { value: 'open' }, 'open'),
      el('option', { value: 'acknowledged' }, 'acknowledged'),
      el('option', { value: 'escalated' }, 'escalated'),
      el('option', { value: 'dismissed' }, 'dismissed'),
      el('option', { value: 'resolved' }, 'resolved')
    );
    statusSelect.value = state.eventFilters.status;

    const camSelect = el('select', {
      className: 'select select-sm',
      style: { width: '160px' },
      'aria-label': 'Filter by camera',
      onChange: (ev) => {
        state.eventFilters.cameraId = ev.target.value;
        state.eventsOffset = 0;
        fetchEvents(true);
      },
    });

    const searchInput = el('input', {
      type: 'search',
      className: 'input input-sm',
      placeholder: 'Search summaries…',
      value: state.eventFilters.q,
      'aria-label': 'Search event summaries',
      onInput: (ev) => {
        state.eventFilters.q = ev.target.value;
        state.eventsOffset = 0;
        window.clearTimeout(eventsSearchTimer);
        eventsSearchTimer = window.setTimeout(() => fetchEvents(true), 240);
      },
    });

    const countSpan = el('span', { className: 'ml-auto mono text-zinc-500', style: { fontSize: '11px' } }, `${state.events.total} results`);
    const exportCsvBtn = el(
      'button',
      {
        type: 'button',
        className: 'btn btn-ghost btn-xs',
        title: 'Download filtered events as RFC 4180 CSV',
        onClick: () => exportEvents('csv', exportCsvBtn),
      },
      iconSvg('fileDown', 13),
      'Export CSV'
    );
    const exportJsonBtn = el(
      'button',
      {
        type: 'button',
        className: 'btn btn-ghost btn-xs',
        title: 'Download filtered events as JSON',
        onClick: () => exportEvents('json', exportJsonBtn),
      },
      iconSvg('fileJson', 13),
      'Export JSON'
    );
    const resultsContainer = el('div', { className: 'panel' });

    eventsRefs = { sevSelect, statusSelect, camSelect, searchInput, countSpan, resultsContainer };
    populateEventsCameraFilter();

    const filterBar = el(
      'div',
      { className: 'filter-bar' },
      el('div', { className: 'section-label', style: { paddingRight: '4px' } }, 'Filters'),
      sevSelect,
      statusSelect,
      camSelect,
      el('div', { className: 'search-wrap' }, iconSvg('search', 14), searchInput),
      countSpan,
      el('div', { className: 'row', style: { gap: '6px' } }, exportCsvBtn, exportJsonBtn)
    );

    clear(mainEl);
    mainEl.appendChild(el('div', { className: 'stack-md animate-fade-in' }, filterBar, resultsContainer));
    renderEventsResults();
  }

  function populateEventsCameraFilter() {
    if (!eventsRefs) return;
    const sel = eventsRefs.camSelect;
    clear(sel);
    sel.appendChild(el('option', { value: 'all' }, 'all cameras'));
    for (const c of state.cameras) {
      sel.appendChild(el('option', { value: c.id }, `${c.id} · ${c.name}`));
    }
    sel.value = state.eventFilters.cameraId;
    if (sel.value !== state.eventFilters.cameraId) {
      sel.value = 'all';
    }
  }

  function renderEventsResults() {
    if (!eventsRefs) return;
    const { total, items } = state.events;
    eventsRefs.countSpan.textContent = `${total} result${total === 1 ? '' : 's'}`;

    const tbody = el('tbody');
    if (!state.eventsLoaded && state.eventsLoading) {
      for (let i = 0; i < 6; i++) {
        tbody.appendChild(el('tr', null, el('td', { colSpan: 11 }, el('div', { className: 'skeleton', style: { height: '20px' } }))));
      }
    } else if (items.length === 0) {
      tbody.appendChild(
        el(
          'tr',
          null,
          el(
            'td',
            { colSpan: 11, style: { padding: '20px' } },
            emptyStateEl('siren', 'No events match the current filters', 'Try widening severity/status or clearing the search.')
          )
        )
      );
    } else {
      for (const e of items) {
        tbody.appendChild(
          el(
            'tr',
            { className: 'is-clickable', onClick: () => openEventModal(e.id) },
            el('td', { className: 'mono text-zinc-300', style: { whiteSpace: 'nowrap', fontSize: '11px' } }, e.id),
            el('td', null, severityBadge(e.severity)),
            el(
              'td',
              null,
              el(
                'span',
                { className: 'row text-zinc-300', style: { whiteSpace: 'nowrap', gap: '6px' } },
                iconSvg(eventIconName(e.type), 14, 'text-zinc-500'),
                el('span', { className: 'mono', style: { fontSize: '11px' } }, String(e.type || '').replace(/_/g, ' '))
              )
            ),
            el('td', { className: 'mono text-zinc-400', style: { whiteSpace: 'nowrap', fontSize: '11px' } }, e.cameraId),
            el('td', { className: 'mono text-zinc-300', style: { fontSize: '11px' } }, e.object || '—'),
            el('td', { className: 'mono tabular text-zinc-300', style: { fontSize: '11px' } }, pct(e.confidence, 1)),
            el('td', { className: 'mono text-emerald-400', style: { fontSize: '11px' } }, e.personTrack !== null && e.personTrack !== undefined ? `#${e.personTrack}` : '—'),
            el('td', { className: 'truncate text-zinc-400', style: { maxWidth: '130px', fontSize: '12px' }, title: e.zone || '' }, e.zone || '—'),
            el('td', { className: 'mono tabular text-zinc-400', style: { fontSize: '11px' } }, String(e.framesConfirmed)),
            el('td', { className: 'mono text-zinc-500', style: { whiteSpace: 'nowrap', fontSize: '10px' }, title: formatTimestamp(e.timestamp) }, timeAgo(e.timestamp)),
            el('td', null, statusBadge(e.status))
          )
        );
      }
    }

    const table = el(
      'table',
      { className: 'soc-table' },
      el(
        'thead',
        null,
        el('tr', null, ...['ID', 'SEV', 'TYPE', 'CAMERA', 'OBJECT', 'CONF', 'PTRK', 'ZONE', 'FRM', 'TIME', 'STATUS'].map((h) => el('th', null, h)))
      ),
      tbody
    );

    const pageStart = total === 0 ? 0 : state.eventsOffset + 1;
    const pageEnd = Math.min(state.eventsOffset + EVENTS_LIMIT, total);

    const footer = el(
      'div',
      { className: 'table-footer' },
      el(
        'span',
        { className: 'mono text-zinc-500', style: { fontSize: '10px' } },
        total === 0 ? 'no results' : `showing ${pageStart}–${pageEnd} of ${total} · limit ${EVENTS_LIMIT}`
      ),
      el(
        'div',
        { className: 'row', style: { gap: '6px' } },
        el(
          'button',
          {
            type: 'button',
            className: 'btn btn-ghost btn-xs',
            disabled: state.eventsOffset === 0,
            onClick: () => {
              state.eventsOffset = Math.max(0, state.eventsOffset - EVENTS_LIMIT);
              fetchEvents(true);
            },
          },
          iconSvg('chevronLeft', 12),
          'PREV'
        ),
        el(
          'button',
          {
            type: 'button',
            className: 'btn btn-ghost btn-xs',
            disabled: pageEnd >= total,
            onClick: () => {
              state.eventsOffset += EVENTS_LIMIT;
              fetchEvents(true);
            },
          },
          'NEXT',
          iconSvg('chevronRight', 12)
        )
      )
    );

    clear(eventsRefs.resultsContainer);
    eventsRefs.resultsContainer.appendChild(el('div', { className: 'table-scroll soc-scroll' }, table));
    eventsRefs.resultsContainer.appendChild(footer);
  }

  // ─── Tab 4: Tracks ──────────────────────────────────────────────────────

  function renderTracksTab() {
    const statuses = [
      { key: 'active', label: 'ACTIVE' },
      { key: 'escalated', label: 'ESCALATED' },
      { key: 'ended', label: 'ENDED' },
      { key: 'all', label: 'ALL' },
    ];

    const header = el(
      'div',
      { className: 'row-wrap' },
      el(
        'div',
        null,
        el('h2', { className: 'text-zinc-200', style: { margin: '0', fontSize: '14px', fontWeight: '600', letterSpacing: '0.03em' } }, 'Object Tracking'),
        el(
          'p',
          { className: 'text-zinc-500', style: { margin: '2px 0 0', fontSize: '12px' } },
          `multi-frame confirmed tracks · never single-frame detections · ${state.sse.status === 'connected' ? 'SSE live' : 'live 3s polling'}`
        )
      ),
      el(
        'div',
        { className: 'segmented ml-auto' },
        ...statuses.map((s) =>
          el(
            'button',
            {
              type: 'button',
              className: `segmented-btn${state.tracksStatus === s.key ? ' is-active' : ''}`,
              onClick: () => {
                if (state.tracksStatus === s.key) return;
                state.tracksStatus = s.key;
                renderTracksTab();
                fetchTracks(true);
              },
            },
            s.label
          )
        )
      ),
      el('span', { className: 'mono text-zinc-500', style: { fontSize: '11px' } }, `${state.tracks.total} track${state.tracks.total === 1 ? '' : 's'}`)
    );

    let body;
    if (!state.tracksLoaded) {
      body = el('div', { className: 'cards-3-grid' }, ...Array.from({ length: 6 }, () => el('div', { className: 'skeleton', style: { height: '150px' } })));
    } else if (state.tracks.items.length === 0) {
      const label = state.tracksStatus === 'all' ? '' : `${state.tracksStatus} `;
      body = emptyStateEl('route', `No ${label}tracks right now`, 'Multi-frame confirmed tracks from live camera workers will appear here.');
    } else {
      body = el(
        'div',
        { className: 'cards-3-grid' },
        ...state.tracks.items.map((t) =>
          el(
            'button',
            { type: 'button', className: 'track-card', onClick: () => openTrackModal(t.id) },
            el(
              'div',
              { className: 'row', style: { width: '100%' } },
              el(
                'span',
                {
                  style: {
                    display: 'inline-flex',
                    alignItems: 'center',
                    justifyContent: 'center',
                    width: '28px',
                    height: '28px',
                    borderRadius: '4px',
                    border: '1px solid var(--zinc-800)',
                    background: 'var(--zinc-950)',
                    flexShrink: '0',
                  },
                },
                iconSvg(objectIconName(t.objectType), 14, '', objectMeta(t.objectType).hex)
              ),
              el('span', { className: 'mono text-zinc-100', style: { fontSize: '14px', fontWeight: '600' } }, `${trackPrefix(t.objectType)}#${t.trackNum}`),
              objectChip(t.objectType),
              el('span', { className: 'ml-auto' }, statusBadge(t.status))
            ),
            confidenceBarEl(t.confidence, true),
            el(
              'div',
              { className: 'meta-grid-3', style: { width: '100%' } },
              metaCellEl('camera', t.cameraId),
              metaCellEl('frames', String(t.framesConfirmed)),
              metaCellEl('zone', t.currentZone || '—', false)
            ),
            el(
              'div',
              { className: 'mono text-zinc-600', style: { width: '100%', fontSize: '10px', paddingTop: '6px', borderTop: '1px solid rgba(39,39,42,0.7)' } },
              `seen ${timeAgo(t.firstSeen)} → last ${timeAgo(t.lastSeen)}`
            )
          )
        )
      );
    }

    clear(mainEl);
    mainEl.appendChild(el('div', { className: 'stack-md' }, header, body));
  }

  // ─── Tab 5: Rules ───────────────────────────────────────────────────────

  function priorityChevronsEl(priority) {
    const p = Number(priority) || 1;
    return el(
      'span',
      { className: 'row', style: { gap: '0' }, title: `priority ${p}/3` },
      ...[1, 2, 3].map((i) =>
        iconSvg('chevronRight', 13, i <= p ? 'text-emerald-400' : 'text-zinc-600')
      )
    );
  }

  function renderRulesTab() {
    const intro = el(
      'div',
      { className: 'intro-banner' },
      el(
        'div',
        { className: 'row-wrap', style: { alignItems: 'flex-start', gap: '12px' } },
        el(
          'div',
          { className: 'soc-brand-mark', style: { width: '36px', height: '36px' } },
          iconSvg('rules', 18)
        ),
        el(
          'div',
          { className: 'flex-1' },
          el('h2', { className: 'text-zinc-100', style: { margin: '0', fontSize: '14px', fontWeight: '600' } }, 'Event Engine — the platform’s brain'),
          el(
            'p',
            { className: 'text-zinc-500', style: { margin: '4px 0 0', maxWidth: '780px', fontSize: '12px', lineHeight: '1.55' } },
            'YOLO26 is only the perception engine. This rule engine turns temporally verified, zone-aware tracks into security events. All conditions in a rule are ANDed; updates take effect immediately on the live ingest pipeline.'
          )
        ),
        el(
          'button',
          { type: 'button', className: 'btn btn-emerald', onClick: () => openRuleFormModal(null) },
          iconSvg('plus', 14),
          'NEW RULE'
        )
      )
    );

    let body;
    if (!state.rulesLoaded) {
      body = el('div', { className: 'cards-3-grid' }, ...Array.from({ length: 6 }, () => el('div', { className: 'skeleton', style: { height: '200px' } })));
    } else if (state.rules.length === 0) {
      body = emptyStateEl('rules', 'No rules configured', 'Create an AND-conditioned rule to raise alerts on verified detections.');
    } else {
      body = el(
        'div',
        { className: 'cards-3-grid' },
        ...state.rules.map((r) => {
          const conditions = Array.isArray(r.conditions) ? r.conditions : [];
          const toggleBtn = el(
            'button',
            {
              type: 'button',
              role: 'switch',
              'aria-checked': r.enabled ? 'true' : 'false',
              'aria-label': `Toggle rule ${r.name}`,
              className: `switch${r.enabled ? ' is-checked' : ''}`,
              onClick: async () => {
                toggleBtn.disabled = true;
                try {
                  await apiSend(`/api/rules/${encodeURIComponent(r.id)}`, 'PATCH', { enabled: !r.enabled });
                  showToast('success', `${r.name} ${!r.enabled ? 'enabled' : 'disabled'}`);
                  await fetchRules();
                } catch (err) {
                  showToast('error', 'Update failed', err.message);
                  toggleBtn.disabled = false;
                }
              },
            },
            el('span', { className: 'switch-thumb' })
          );

          const condNodes = [el('span', { className: 'mono text-zinc-600', style: { fontSize: '9px', fontWeight: '700', letterSpacing: '0.18em' } }, 'IF')];
          conditions.forEach((c, idx) => {
            if (idx > 0) {
              condNodes.push(el('span', { className: 'mono text-zinc-600', style: { fontSize: '8px', fontWeight: '700', letterSpacing: '0.14em' } }, 'AND'));
            }
            condNodes.push(el('code', { className: 'code-chip' }, conditionToken(c)));
          });

          return el(
            'div',
            { className: `rule-card${r.enabled ? '' : ' is-disabled'}` },
            el(
              'div',
              { className: 'row', style: { alignItems: 'center' } },
              el('div', { className: 'flex-1 truncate mono text-zinc-100', style: { fontSize: '13px', fontWeight: '600' }, title: r.name }, r.name),
              severityBadge(r.severity),
              priorityChevronsEl(r.priority),
              toggleBtn,
              el(
                'button',
                {
                  type: 'button',
                  className: 'icon-btn',
                  title: 'Duplicate rule',
                  'aria-label': `Duplicate ${r.name}`,
                  onClick: () => openRuleFormModal(r),
                },
                iconSvg('copy', 14)
              ),
              el(
                'button',
                {
                  type: 'button',
                  className: 'icon-btn icon-btn--danger',
                  title: 'Delete rule',
                  'aria-label': `Delete ${r.name}`,
                  onClick: () =>
                    openConfirmDialog({
                      title: `Delete rule “${r.name}”?`,
                      description: 'The event engine will stop evaluating this rule immediately. This cannot be undone.',
                      confirmLabel: 'DELETE RULE',
                      confirmClass: 'btn-red',
                      onConfirm: async () => {
                        await apiSend(`/api/rules/${encodeURIComponent(r.id)}`, 'DELETE');
                        showToast('success', `Rule “${r.name}” deleted`);
                        await fetchRules();
                      },
                    }),
                },
                iconSvg('trash', 14)
              )
            ),
            el('p', { className: 'line-clamp-2 text-zinc-500', style: { margin: '0', minHeight: '34px', fontSize: '12px' } }, r.description || '—'),
            el(
              'div',
              { className: 'stack-sm', style: { gap: '6px' } },
              el('div', { className: 'row-wrap', style: { gap: '5px' } }, ...condNodes),
              el(
                'div',
                { className: 'row-wrap', style: { gap: '6px' } },
                el('span', { className: 'mono text-zinc-600', style: { fontSize: '9px', fontWeight: '700', letterSpacing: '0.18em' } }, 'THEN'),
                el('code', { className: 'code-chip' }, r.action),
                el('span', { className: 'mono text-zinc-500', style: { fontSize: '10px' } }, `→ ${r.severity}`)
              )
            ),
            el(
              'div',
              { className: 'row-between mono text-zinc-500', style: { fontSize: '10px', paddingTop: '8px', borderTop: '1px solid rgba(39,39,42,0.7)', marginTop: 'auto' } },
              el('span', null, 'hits ', el('span', { className: 'tabular text-zinc-200' }, String(r.hits ?? 0))),
              el('span', null, `last ${r.lastTriggered ? timeAgo(r.lastTriggered) : 'never'}`)
            )
          );
        })
      );
    }

    clear(mainEl);
    mainEl.appendChild(el('div', { className: 'stack-md' }, intro, body));
  }

  // ─── Tab 6: Models ──────────────────────────────────────────────────────

  async function changeModelStatus(model, status) {
    try {
      await apiSend(`/api/models/${encodeURIComponent(model.id)}`, 'PATCH', { status });
      showToast(
        'success',
        `${model.id} → ${status}`,
        status === 'active'
          ? 'Registry metadata updated (previous active archived). Restart workers with matching SOC_MODEL_PATH weights.'
          : 'Registry status updated.'
      );
      await Promise.all([fetchModels(), fetchDashboard()]);
    } catch (err) {
      showToast('error', 'Model update failed', err.message);
    }
  }

  function renderModelsTab() {
    if (!state.modelsLoaded) {
      clear(mainEl);
      mainEl.appendChild(
        el(
          'div',
          { className: 'stack-md' },
          el('div', { className: 'skeleton', style: { height: '180px' } }),
          el('div', { className: 'skeleton', style: { height: '96px' } }),
          el('div', { className: 'skeleton', style: { height: '240px' } })
        )
      );
      return;
    }

    const models = state.models.models || [];
    const pipeline = state.models.exportPipeline || [];
    const active = models.find((m) => m.status === 'active');
    const others = models.filter((m) => !active || m.id !== active.id);
    const pipelineIcons = ['brain', 'clipboardCheck', 'box', 'fileDown', 'cpu'];

    const root = el('div', { className: 'stack-md' });

    // Header action row
    root.appendChild(
      el(
        'div',
        { className: 'row-between' },
        el(
          'div',
          null,
          el('h2', { className: 'text-zinc-200', style: { margin: '0', fontSize: '14px', fontWeight: '600', letterSpacing: '0.03em' } }, 'Model Registry & Provenance'),
          el('p', { className: 'text-zinc-500', style: { margin: '2px 0 0', fontSize: '12px' } }, `${models.length} registered version${models.length === 1 ? '' : 's'} · metadata & provenance tracking`)
        ),
        el(
          'button',
          { type: 'button', className: 'btn btn-emerald', onClick: openRegisterModelModal },
          iconSvg('plus', 14),
          'REGISTER MODEL'
        )
      )
    );

    // Active model hero
    if (active) {
      const m = active.metrics || {};
      const metricDefs = [
        ['mAP@50', fmtMetric('mAP50', m.mAP50)],
        ['Precision', fmtMetric('precision', m.precision)],
        ['Recall', fmtMetric('recall', m.recall)],
        ['Latency', fmtMetric('latencyMs', m.latencyMs)],
        ['FPS', fmtMetric('fps', m.fps)],
        ['FP rate', fmtMetric('falsePositiveRate', m.falsePositiveRate)],
        ['FN rate', fmtMetric('falseNegativeRate', m.falseNegativeRate)],
      ];
      root.appendChild(
        el(
          'div',
          { className: 'hero-model-card' },
          el(
            'div',
            { className: 'row-wrap', style: { gap: '12px' } },
            el('div', { className: 'soc-brand-mark', style: { width: '40px', height: '40px' } }, iconSvg('brain', 20)),
            el(
              'div',
              null,
              el('div', { className: 'section-label' }, 'Active registry model · provenance record'),
              el(
                'div',
                { className: 'row-wrap', style: { marginTop: '2px' } },
                el('span', { className: 'mono text-zinc-50', style: { fontSize: '18px', fontWeight: '700' } }, active.id),
                modelStatusBadge(active.status)
              )
            ),
            el('div', { className: 'row-wrap ml-auto', style: { gap: '6px' } }, ...(active.formats || []).map(formatBadge))
          ),
          el(
            'div',
            { className: 'metrics-grid' },
            ...metricDefs.map(([lbl, val]) =>
              el(
                'div',
                { className: 'metric-cell' },
                el('div', { className: 'section-label', style: { fontSize: '9px', color: 'var(--zinc-600)' } }, lbl),
                el('div', { className: 'metric-val' }, val)
              )
            )
          ),
          el(
            'div',
            { className: 'row-wrap mono text-zinc-500', style: { marginTop: '12px', fontSize: '10px', gap: '6px 18px' } },
            el('span', null, 'dataset: ', el('span', { className: 'text-zinc-300' }, active.datasetSize ? `${Number(active.datasetSize).toLocaleString()} images` : '—')),
            el('span', null, 'trained: ', el('span', { className: 'text-zinc-300' }, active.trainedAt ? String(active.trainedAt).slice(0, 10) : '—')),
            el('span', null, 'variant: ', el('span', { className: 'text-zinc-300' }, active.variant)),
            el('span', null, 'tier: ', el('span', { className: 'text-zinc-300' }, active.tier)),
            active.notes ? el('span', null, 'notes: ', el('span', { className: 'text-zinc-300' }, active.notes)) : null
          )
        )
      );
    } else {
      root.appendChild(
        emptyStateEl('brain', 'No active model version registered', 'Register a model version to record evaluation metrics and provenance metadata.')
      );
    }

    // Export pipeline
    if (pipeline.length > 0) {
      const steps = [];
      pipeline.forEach((step, i) => {
        const isFinal = i === pipeline.length - 1;
        steps.push(
          el(
            'div',
            { className: `pipeline-step${isFinal ? ' pipeline-step--final' : ''}` },
            iconSvg(pipelineIcons[i] || 'box', 16, isFinal ? 'text-emerald-400' : 'text-zinc-400'),
            el('span', { className: 'text-zinc-200', style: { fontSize: '12px', fontWeight: '500', lineHeight: '1.3' } }, step),
            el('span', { className: 'mono text-zinc-600', style: { fontSize: '9px' } }, `step ${i + 1}`)
          )
        );
        if (!isFinal) {
          steps.push(el('span', { className: 'mono text-zinc-600', style: { alignSelf: 'center' } }, '→'));
        }
      });
      root.appendChild(
        el(
          'div',
          { className: 'panel panel-pad panel-pad-lg' },
          el('div', { className: 'section-label', style: { marginBottom: '12px' } }, 'Export pipeline · train once, deploy everywhere'),
          el('div', { className: 'pipeline-strip soc-scroll' }, ...steps)
        )
      );
    }

    // Registry Table
    const tbody = el('tbody');
    const orderedModels = active ? [active, ...others] : others;
    if (orderedModels.length === 0) {
      tbody.appendChild(
        el('tr', null, el('td', { colSpan: 9, style: { padding: '24px', textAlign: 'center', color: 'var(--zinc-500)' } }, 'No model versions in registry yet.'))
      );
    } else {
      for (const m of orderedModels) {
        const isAct = m.status === 'active';
        const rawMap50 = m.metrics && m.metrics.mAP50 !== undefined && m.metrics.mAP50 !== null ? Number(m.metrics.mAP50) : null;
        const map50Val = rawMap50 !== null && !Number.isNaN(rawMap50) ? rawMap50 : null;
        const actionCell = isAct
          ? el('span', { className: 'mono text-zinc-500', style: { fontSize: '10px' } }, 'active record')
          : el(
              'div',
              { className: 'row', style: { justifyContent: 'flex-end', gap: '6px' } },
              el(
                'button',
                {
                  type: 'button',
                  className: 'btn btn-emerald btn-xs',
                  onClick: () =>
                    openConfirmDialog({
                      title: `Promote ${m.id} to active?`,
                      description:
                        'Only one registry record can be active at a time; promoting this version archives the current active record. Note: registry promotion updates metadata and provenance only — camera workers load their configured local weights (SOC_MODEL_PATH) and must be updated separately to switch inference weights.',
                      confirmLabel: 'PROMOTE',
                      confirmClass: 'btn-emerald',
                      onConfirm: () => changeModelStatus(m, 'active'),
                    }),
                },
                iconSvg('arrowUpCircle', 12),
                'PROMOTE'
              ),
              el(
                'button',
                {
                  type: 'button',
                  className: 'btn btn-amber btn-xs',
                  disabled: m.status === 'shadow',
                  onClick: () => changeModelStatus(m, 'shadow'),
                },
                'SHADOW'
              ),
              el(
                'button',
                {
                  type: 'button',
                  className: 'btn btn-ghost btn-xs',
                  disabled: m.status === 'archived',
                  onClick: () => changeModelStatus(m, 'archived'),
                },
                'ARCHIVE'
              )
            );

        tbody.appendChild(
          el(
            'tr',
            { className: isAct ? 'is-active-row' : '' },
            el('td', { className: `mono ${isAct ? 'text-emerald-300' : 'text-zinc-200'}`, style: { whiteSpace: 'nowrap', fontSize: '11px', fontWeight: isAct ? '600' : '400' } }, isAct ? `${m.id} ●` : m.id),
            el('td', null, el('span', { className: 'code-chip' }, m.variant)),
            el('td', { className: 'mono text-zinc-400', style: { fontSize: '11px' } }, m.tier),
            el('td', null, el('div', { className: 'row-wrap', style: { gap: '4px' } }, ...(m.formats || []).map(formatBadge))),
            el(
              'td',
              null,
              el(
                'div',
                { className: 'row', style: { gap: '8px' } },
                el('div', { className: 'conf-track', style: { width: '64px', flex: 'none' } }, el('div', { className: 'conf-fill', style: { width: `${map50Val !== null ? Math.round(clamp01(map50Val) * 100) : 0}%`, backgroundColor: '#10b981' } })),
                el('span', { className: 'mono tabular text-zinc-300', style: { fontSize: '10px' } }, map50Val !== null ? map50Val.toFixed(2) : '—')
              )
            ),
            el('td', { className: 'mono tabular text-zinc-400', style: { fontSize: '11px' } }, m.datasetSize ? Number(m.datasetSize).toLocaleString() : '—'),
            el('td', { className: 'mono text-zinc-500', style: { whiteSpace: 'nowrap', fontSize: '10px' } }, m.trainedAt ? String(m.trainedAt).slice(0, 10) : '—'),
            el('td', null, modelStatusBadge(m.status)),
            el('td', { style: { textAlign: 'right', whiteSpace: 'nowrap' } }, actionCell)
          )
        );
      }
    }

    root.appendChild(
      el(
        'div',
        { className: 'panel' },
        el(
          'div',
          { className: 'panel-header' },
          el('div', { className: 'section-label' }, `Model registry · ${models.length} versions`),
          el('span', { className: 'ml-auto mono text-zinc-600', style: { fontSize: '10px' } }, 'single-active constraint enforced by API')
        ),
        el(
          'div',
          { className: 'table-scroll soc-scroll' },
          el(
            'table',
            { className: 'soc-table' },
            el('thead', null, el('tr', null, ...['MODEL', 'VARIANT', 'TIER', 'FORMATS', 'mAP@50', 'DATASET', 'TRAINED', 'STATUS', 'ACTIONS'].map((h) => el('th', null, h)))),
            tbody
          )
        )
      )
    );

    // Provenance & Worker Weights Notice
    root.appendChild(
      el(
        'div',
        { className: 'callout-amber' },
        iconSvg('alertTriangle', 16, 'text-amber-400'),
        el(
          'div',
          null,
          el('div', { className: 'section-label', style: { marginBottom: '4px', color: 'rgba(245,158,11,0.85)' } }, 'Alert provenance & worker weight loading'),
          el(
            'p',
            { className: 'text-zinc-400', style: { margin: '0', maxWidth: '880px', fontSize: '12px', lineHeight: '1.6' } },
            'Registry promotion updates ',
            el('span', { className: 'text-zinc-100' }, 'metadata and provenance records only'),
            ' — it does not push binary weights over the network. Camera workers (',
            el('code', { className: 'code-chip text-emerald-300' }, 'soc-worker'),
            ') always load their configured local weights file (',
            el('code', { className: 'code-chip text-amber-300' }, 'SOC_MODEL_PATH'),
            ') and report its exact ',
            el('code', { className: 'code-chip text-emerald-300' }, 'sha256:…'),
            ' digest in every ingested frame and generated event. Promoting a registry entry never rewrites historical alert provenance.'
          )
        )
      )
    );

    root.appendChild(
      el(
        'div',
        { className: 'mono text-zinc-600', style: { textAlign: 'right', fontSize: '10px' } },
        `registry synced · latest training ${active && active.trainedAt ? timeAgo(active.trainedAt) : '—'}`
      )
    );

    clear(mainEl);
    mainEl.appendChild(root);
  }

  // ─── Tab 7: Architecture ────────────────────────────────────────────────

  function nodeChipEl(node) {
    const tint = KIND_BADGE[node.kind] || 'badge--muted';
    const hasDetails = Array.isArray(node.details) && node.details.length > 0;
    return el(
      'div',
      { className: `node-chip ${tint}`, tabIndex: hasDetails ? '0' : undefined },
      el('div', { className: 'text-zinc-100', style: { fontSize: '11px', fontWeight: '600', lineHeight: '1.25' } }, node.label),
      el('div', { className: 'mono', style: { marginTop: '2px', fontSize: '8px', letterSpacing: '0.14em', opacity: '0.85' } }, kindLabel(node.kind)),
      hasDetails
        ? el(
            'div',
            { className: 'node-chip-details' },
            ...node.details.map((d) => el('div', null, `· ${d}`))
          )
        : null
    );
  }

  function horizontalGraphEl(graph) {
    const edgeMap = new Map();
    (graph.edges || []).forEach((e) => edgeMap.set(`${e.from}->${e.to}`, e));
    const items = [];
    const nodes = graph.nodes || [];
    nodes.forEach((n, i) => {
      items.push(nodeChipEl(n));
      if (i < nodes.length - 1) {
        const edge = edgeMap.get(`${n.id}->${nodes[i + 1].id}`);
        items.push(
          el(
            'div',
            { style: { display: 'flex', flexDirection: 'column', alignItems: 'center', lineHeight: '1', flexShrink: '0' } },
            el('span', { className: 'mono text-zinc-500', style: { fontSize: '12px' } }, '→'),
            edge
              ? el(
                  'span',
                  { className: `mono ${edge.optional ? 'text-zinc-600' : 'text-zinc-500'}`, style: { fontSize: '8px', marginTop: '2px', whiteSpace: 'nowrap' } },
                  edge.label || (edge.optional ? 'optional' : '')
                )
              : null
          )
        );
      }
    });
    return el('div', { className: 'graph-flow soc-scroll' }, ...items);
  }

  function layeredGraphEl(graph) {
    const groups = [
      { kinds: ['source'], title: 'Sensing' },
      { kinds: ['ai', 'ai_output'], title: 'Detection' },
      { kinds: ['logic'], title: 'Temporal verification & reasoning' },
      { kinds: ['intermediate'], title: 'Output' },
      { kinds: ['optional_ai', 'optional_logic'], title: 'Optional enrichment' },
    ];
    const nodes = graph.nodes || [];
    const edges = graph.edges || [];
    const rows = groups
      .map((g) => ({
        title: g.title,
        kinds: g.kinds,
        nodes: nodes.filter((n) => g.kinds.includes(n.kind)),
      }))
      .filter((r) => r.nodes.length > 0);

    function edgesBetween(fromKinds, toKinds) {
      const fromIds = new Set(nodes.filter((n) => fromKinds.includes(n.kind)).map((n) => n.id));
      const toIds = new Set(nodes.filter((n) => toKinds.includes(n.kind)).map((n) => n.id));
      return edges.filter((e) => fromIds.has(e.from) && toIds.has(e.to)).map((e) => e.label || 'flow');
    }

    const wrap = el('div', { className: 'stack-sm', style: { gap: '6px' } });
    rows.forEach((row, i) => {
      wrap.appendChild(
        el(
          'div',
          { className: 'layer-box' },
          el('div', { className: 'section-label', style: { fontSize: '9px', color: 'var(--zinc-600)', marginBottom: '6px' } }, row.title),
          el('div', { className: 'row-wrap', style: { gap: '6px' } }, ...row.nodes.map(nodeChipEl))
        )
      );
      if (i < rows.length - 1) {
        const labels = edgesBetween(row.kinds, rows[i + 1].kinds).slice(0, 3);
        wrap.appendChild(
          el(
            'div',
            { className: 'row', style: { justifyContent: 'center', gap: '8px', padding: '2px 0' } },
            el('span', { className: 'mono text-zinc-600', style: { fontSize: '12px' } }, '↓'),
            ...labels.map((lbl) => el('span', { className: 'mono text-zinc-600', style: { fontSize: '9px' } }, lbl))
          )
        );
      }
    });
    return wrap;
  }

  function graphCardEl(title, iconName, graph, contentNode) {
    const uniqueKinds = Array.from(new Set((graph.nodes || []).map((n) => n.kind)));
    return el(
      'div',
      { className: 'panel panel-pad panel-pad-lg' },
      el(
        'div',
        { className: 'row-wrap', style: { marginBottom: '6px' } },
        iconSvg(iconName, 16, 'text-emerald-400'),
        el('h3', { className: 'text-zinc-100', style: { margin: '0', fontSize: '14px', fontWeight: '600' } }, title),
        el('span', { className: 'code-chip text-zinc-500' }, `${(graph.nodes || []).length} nodes · ${(graph.edges || []).length} edges`)
      ),
      graph.rationale ? el('p', { className: 'text-zinc-500', style: { margin: '0 0 6px', fontSize: '12px' } }, graph.rationale) : null,
      graph.notes
        ? el(
            'p',
            { className: 'mono text-zinc-600', style: { margin: '0 0 10px', fontSize: '10px' } },
            `note: ${Array.isArray(graph.notes) ? graph.notes.join(' · ') : graph.notes}`
          )
        : null,
      el('div', { style: { marginBottom: '12px' } }, contentNode),
      el('div', { className: 'row-wrap', style: { gap: '6px' } }, ...uniqueKinds.map((k) => badgeEl(kindLabel(k), `${KIND_BADGE[k] || 'badge--muted'} badge-sm`)))
    );
  }

  function renderArchitectureTab() {
    if (!state.architectureLoaded) {
      clear(mainEl);
      if (state.architectureError) {
        mainEl.appendChild(
          el(
            'div',
            { className: 'stack-md' },
            emptyStateEl('alertTriangle', 'Failed to load architecture specification', state.architectureError),
            el(
              'div',
              { style: { textAlign: 'center' } },
              el('button', { type: 'button', className: 'btn btn-emerald', onClick: () => fetchArchitecture(true) }, 'RETRY')
            )
          )
        );
        return;
      }
      mainEl.appendChild(
        el(
          'div',
          { className: 'stack-md' },
          el('div', { className: 'skeleton', style: { height: '84px' } }),
          el('div', { className: 'skeleton', style: { height: '160px' } }),
          el('div', { className: 'skeleton', style: { height: '160px' } })
        )
      );
      return;
    }

    const { metadata, architecture, sources, roadmap, yolo26_capabilities: caps } = state.architecture;
    const root = el('div', { className: 'stack-md animate-fade-in' });

    // Toolbar
    root.appendChild(
      el(
        'div',
        { className: 'panel panel-pad row-between' },
        el(
          'div',
          { className: 'flex-1' },
          el('h2', { className: 'text-zinc-100', style: { margin: '0', fontSize: '14px', fontWeight: '600' } }, metadata.title),
          el('p', { className: 'mono text-zinc-500', style: { margin: '4px 0 0', fontSize: '10px' } }, `v${metadata.version} · generated ${metadata.generated_date} · doc ${metadata.doc_id}`)
        ),
        el(
          'a',
          { href: '/api/architecture', download: 'yolo26-security-platform.json', className: 'btn btn-emerald' },
          iconSvg('fileJson', 14),
          'DOWNLOAD SPEC JSON'
        )
      )
    );

    // Design Principle
    root.appendChild(
      el(
        'div',
        { className: 'callout-amber' },
        iconSvg('shieldCheck', 16, 'text-amber-400'),
        el(
          'div',
          null,
          el('div', { className: 'section-label', style: { marginBottom: '4px', color: 'rgba(245,158,11,0.85)' } }, 'Design principle'),
          el('p', { className: 'text-zinc-300', style: { margin: '0', maxWidth: '960px', fontSize: '12px', lineHeight: '1.6' } }, metadata.design_principle)
        )
      )
    );

    // Graphs
    if (architecture.overall_architecture) {
      root.appendChild(graphCardEl(architecture.overall_architecture.title, 'network', architecture.overall_architecture, horizontalGraphEl(architecture.overall_architecture)));
    }
    if (architecture.end_to_end_production) {
      root.appendChild(graphCardEl(architecture.end_to_end_production.title, 'gitBranch', architecture.end_to_end_production, horizontalGraphEl(architecture.end_to_end_production)));
    }
    if (architecture.layered_model_pipeline) {
      root.appendChild(graphCardEl(architecture.layered_model_pipeline.title, 'layers', architecture.layered_model_pipeline, layeredGraphEl(architecture.layered_model_pipeline)));
    }

    // Edge-central pattern + YOLO26 capabilities
    const ecp = architecture.edge_central_pattern;
    const edgeCard = el(
      'div',
      { className: 'panel panel-pad panel-pad-lg' },
      el('div', { className: 'row', style: { marginBottom: '10px' } }, iconSvg('network', 16, 'text-emerald-400'), el('h3', { className: 'text-zinc-100', style: { margin: '0', fontSize: '14px', fontWeight: '600' } }, 'Edge + central pattern')),
      el('p', { className: 'text-zinc-300', style: { margin: '0 0 12px', paddingLeft: '12px', borderLeft: '2px solid rgba(16,185,129,0.5)', fontSize: '12px', fontStyle: 'italic' } }, `“${ecp.principle}”`),
      el('div', { className: 'section-label', style: { marginBottom: '6px' } }, 'Flow'),
      el(
        'ol',
        { className: 'stack-sm', style: { listStyle: 'none', padding: '0', margin: '0 0 12px', gap: '5px' } },
        ...(ecp.flow || []).map((step, i) =>
          el(
            'li',
            { className: 'row text-zinc-300', style: { fontSize: '12px' } },
            el('span', { className: 'mono text-zinc-500', style: { width: '18px', height: '18px', borderRadius: '9999px', border: '1px solid var(--zinc-700)', display: 'inline-flex', alignItems: 'center', justifyContent: 'center', fontSize: '9px', flexShrink: '0' } }, String(i + 1)),
            el('span', { className: 'mono' }, step),
            i < ecp.flow.length - 1 ? el('span', { className: 'mono text-zinc-600', style: { fontSize: '10px' } }, '→') : null
          )
        )
      ),
      el('div', { className: 'section-label', style: { marginBottom: '6px' } }, 'Send to central only'),
      el('div', { className: 'row-wrap', style: { marginBottom: '12px', gap: '6px' } }, ...(ecp.send_to_central_only || []).map((s) => badgeEl(s, 'badge--emerald'))),
      el('div', { className: 'section-label', style: { marginBottom: '6px' } }, 'Benefits'),
      el('ul', { style: { listStyle: 'none', padding: '0', margin: '0 0 10px' } }, ...(ecp.benefits || []).map((b) => el('li', { className: 'text-zinc-400', style: { fontSize: '12px' } }, `· ${b}`))),
      el('p', { className: 'mono text-zinc-600', style: { margin: '0', fontSize: '10px' } }, ecp.edge_behavior)
    );

    const capCard = el(
      'div',
      { className: 'panel panel-pad panel-pad-lg' },
      el('div', { className: 'row', style: { marginBottom: '10px' } }, iconSvg('info', 16, 'text-emerald-400'), el('h3', { className: 'text-zinc-100', style: { margin: '0', fontSize: '14px', fontWeight: '600' } }, 'YOLO26 capabilities')),
      el('p', { className: 'text-zinc-400', style: { margin: '0 0 12px', fontSize: '12px' } }, 'Role: ', el('span', { className: 'text-zinc-200' }, caps.role)),
      el('div', { className: 'section-label', style: { marginBottom: '6px' } }, 'Supported tasks'),
      el('div', { className: 'row-wrap', style: { marginBottom: '12px', gap: '6px' } }, ...(caps.supported_tasks || []).map((t) => el('span', { className: 'code-chip' }, t))),
      el('div', { className: 'section-label', style: { marginBottom: '6px' } }, 'Tracking'),
      el(
        'div',
        { className: 'row-wrap', style: { marginBottom: '12px', gap: '6px' } },
        ...((caps.tracking && caps.tracking.named_options) || []).map((t) => badgeEl(t, 'badge--amber')),
        el(
          'span',
          { className: 'mono text-zinc-500', style: { fontSize: '10px' } },
          `${caps.tracking && caps.tracking.multiple_trackers ? 'multiple trackers' : 'single tracker'} · ReID ${caps.tracking && caps.tracking.reid_options_available ? 'available' : 'n/a'}`
        )
      ),
      el('div', { className: 'section-label', style: { marginBottom: '6px' } }, 'Export formats'),
      el(
        'div',
        { className: 'row-wrap', style: { gap: '6px' } },
        ...(caps.export_formats || []).map((f) => badgeEl(f, 'badge--emerald')),
        caps.nms_free_end_to_end_detection && caps.nms_free_end_to_end_detection.available
          ? el('span', { className: 'code-chip text-zinc-400' }, 'NMS-free end-to-end (optional)')
          : null
      )
    );

    root.appendChild(el('div', { className: 'two-col-grid' }, edgeCard, capCard));

    // Roadmap
    if (roadmap) {
      root.appendChild(
        el(
          'div',
          { className: 'panel panel-pad panel-pad-lg roadmap-grid' },
          el(
            'div',
            null,
            el('div', { className: 'section-label', style: { marginBottom: '8px', color: 'rgba(248,113,113,0.85)' } }, 'V1 exclusions'),
            el('div', { className: 'row-wrap', style: { gap: '6px' } }, ...(roadmap.v1_exclusions || []).map((x) => el('span', { className: 'strikethrough-chip' }, x))),
            el('p', { className: 'text-zinc-600', style: { marginTop: '10px', fontSize: '11px' } }, 'Deliberately out of scope for v1 — perception-first, human-in-the-loop.')
          ),
          el(
            'div',
            null,
            el('div', { className: 'section-label', style: { marginBottom: '8px' } }, 'Build sequence'),
            el(
              'ol',
              { className: 'stack-sm', style: { listStyle: 'none', padding: '0', margin: '0', gap: '6px' } },
              ...(roadmap.build_sequence || []).map((s, i) =>
                el(
                  'li',
                  { className: 'row text-zinc-300', style: { fontSize: '12px' } },
                  el('span', { className: 'mono text-zinc-500', style: { width: '18px', height: '18px', borderRadius: '9999px', border: '1px solid var(--zinc-700)', display: 'inline-flex', alignItems: 'center', justifyContent: 'center', fontSize: '9px', flexShrink: '0' } }, String(i + 1)),
                  s
                )
              )
            )
          ),
          el(
            'div',
            null,
            el('div', { className: 'section-label', style: { marginBottom: '8px' } }, 'Metrics that matter'),
            el('div', { className: 'row-wrap', style: { gap: '6px' } }, ...(roadmap.metrics_that_matter || []).map((m) => badgeEl(m, 'badge--amber'))),
            el('p', { className: 'text-zinc-500', style: { marginTop: '10px', fontSize: '11px' } }, roadmap.yolo26_fit)
          )
        )
      );
    }

    // Sources
    root.appendChild(
      el(
        'div',
        { className: 'panel panel-pad panel-pad-lg' },
        el('div', { className: 'section-label', style: { marginBottom: '12px' } }, 'Sources'),
        el(
          'div',
          { className: 'sources-grid' },
          ...(sources || []).map((s) => {
            const href = safeExternalUrl(s.url);
            const titleEl = href
              ? el(
                  'a',
                  { href, target: '_blank', rel: 'noopener noreferrer', className: 'row text-emerald-300', style: { fontSize: '12px', fontWeight: '500', gap: '6px' } },
                  el('span', { className: 'mono text-zinc-500' }, s.id),
                  s.title,
                  iconSvg('externalLink', 12)
                )
              : el('div', { className: 'text-zinc-300', style: { fontSize: '12px', fontWeight: '500' } }, `${s.id} ${s.title}`);
            return el(
              'div',
              { className: 'sub-box' },
              titleEl,
              el('ul', { style: { listStyle: 'none', padding: '0', margin: '6px 0 0' } }, ...(s.used_for || []).map((u) => el('li', { className: 'text-zinc-500', style: { fontSize: '11px' } }, `· ${u}`)))
            );
          })
        ),
        el(
          'p',
          { className: 'mono text-zinc-600', style: { margin: '12px 0 0', fontSize: '10px' } },
          'machine-readable schema: ',
          el('span', { className: 'text-zinc-400' }, '/spec/yolo26-security-platform.schema.json'),
          ' · served by ',
          el('span', { className: 'text-zinc-400' }, '/api/architecture')
        )
      )
    );

    clear(mainEl);
    mainEl.appendChild(root);
  }

  // ─── Tab 8: Audit & Ops (Webhooks, Retention Maintenance, Audit Log) ────

  function parseWebhookEventTypes(raw) {
    if (!raw || typeof raw !== 'string') return [];
    const tokens = raw
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
    const unique = [];
    const seen = new Set();
    for (const tok of tokens) {
      if (!seen.has(tok)) {
        seen.add(tok);
        unique.push(tok);
      }
    }
    return unique;
  }

  function openWebhookFormModal(existingWebhook = null) {
    const isEdit = Boolean(existingWebhook);
    state.activeModal = { type: 'webhook-form', id: isEdit ? existingWebhook.id : null };
    modalLiveRefs = null;

    const nameIn = el('input', {
      type: 'text',
      className: 'input',
      placeholder: 'SOC PagerDuty / SIEM Relay',
      value: isEdit ? existingWebhook.name || '' : '',
      maxlength: '120',
      required: true,
    });
    const urlIn = el('input', {
      type: 'url',
      className: 'input mono',
      placeholder: 'https://hooks.example.com/soc-alerts',
      value: isEdit ? existingWebhook.url || '' : '',
      maxlength: '2048',
      required: true,
    });
    const minSevSel = el(
      'select',
      { className: 'select mono' },
      ...['info', 'suspicious', 'high', 'critical'].map((s) => el('option', { value: s }, s))
    );
    minSevSel.value = isEdit ? severityOf(existingWebhook.minSeverity) : 'high';

    const eventTypesIn = el('input', {
      type: 'text',
      className: 'input mono',
      placeholder: 'Leave blank for all events, or e.g. weapon_person_association, weapon_detection, zone_intrusion',
      value: isEdit && Array.isArray(existingWebhook.eventTypes) ? existingWebhook.eventTypes.join(', ') : '',
    });

    const secretIn = el('input', {
      type: 'password',
      className: 'input mono',
      placeholder: isEdit
        ? existingWebhook.hasSecret
          ? 'Leave blank to keep existing HMAC secret'
          : 'Optional HMAC-SHA256 signing secret'
        : 'Optional HMAC-SHA256 signing secret (never returned on read)',
      maxlength: '256',
      autocomplete: 'new-password',
    });

    const clearSecretCb =
      isEdit && existingWebhook.hasSecret
        ? el('input', {
            type: 'checkbox',
            onChange: () => {
              secretIn.disabled = clearSecretCb.checked;
              if (clearSecretCb.checked) secretIn.value = '';
            },
          })
        : null;

    const enabledCb = el('input', {
      type: 'checkbox',
      checked: isEdit ? Boolean(existingWebhook.enabled) : true,
    });

    const suggestionChips = el(
      'div',
      { className: 'row-wrap', style: { gap: '4px', marginTop: '4px' } },
      ...WEBHOOK_EVENT_SUGGESTIONS.map((tok) =>
        el(
          'button',
          {
            type: 'button',
            className: 'btn btn-ghost btn-xs',
            onClick: () => {
              const current = parseWebhookEventTypes(eventTypesIn.value);
              if (!current.includes(tok)) {
                current.push(tok);
                eventTypesIn.value = current.join(', ');
              }
            },
          },
          `+ ${tok}`
        )
      )
    );

    const submitBtn = el('button', { type: 'submit', className: 'btn btn-emerald' }, isEdit ? 'SAVE WEBHOOK' : 'CREATE WEBHOOK');

    const form = el(
      'form',
      {
        className: 'stack-md',
        onSubmit: async (ev) => {
          ev.preventDefault();
          const name = nameIn.value.trim();
          const url = urlIn.value.trim();
          const secret = secretIn.value;
          const eventTypes = parseWebhookEventTypes(eventTypesIn.value);

          if (!name || name.length > 120) {
            showToast('error', 'Invalid webhook name', 'Name must be 1–120 characters.');
            return;
          }
          try {
            const parsed = new URL(url);
            if (!['https:', 'http:'].includes(parsed.protocol) || !parsed.hostname) {
              throw new Error('bad scheme');
            }
            if (parsed.username || parsed.password) {
              showToast('error', 'Invalid webhook URL', 'Embedded credentials are not permitted in webhook URLs.');
              return;
            }
          } catch {
            showToast('error', 'Invalid webhook URL', 'Enter a valid https:// URL (or loopback http:// when enabled in dev).');
            return;
          }
          if (eventTypes.length > 32) {
            showToast('error', 'Too many event types', 'At most 32 event type filters are allowed.');
            return;
          }
          for (const tok of eventTypes) {
            if (!FILTER_TOKEN_RE.test(tok)) {
              showToast('error', `Invalid event type “${tok}”`, 'Use 1–64 chars matching [A-Za-z0-9_.:-].');
              return;
            }
          }
          if (secret && secret.length > 256) {
            showToast('error', 'Signing secret too long', 'Maximum 256 characters.');
            return;
          }

          submitBtn.disabled = true;
          try {
            if (isEdit) {
              const payload = {
                name,
                url,
                minSeverity: minSevSel.value,
                eventTypes,
                enabled: enabledCb.checked,
              };
              if (clearSecretCb && clearSecretCb.checked) {
                payload.secret = null;
              } else if (secret) {
                payload.secret = secret;
              }
              await apiSend(`/api/webhooks/${encodeURIComponent(existingWebhook.id)}`, 'PATCH', payload);
              showToast('success', `Webhook “${name}” updated`);
            } else {
              const payload = {
                name,
                url,
                minSeverity: minSevSel.value,
                eventTypes,
                enabled: enabledCb.checked,
              };
              if (secret) {
                payload.secret = secret;
              }
              await apiSend('/api/webhooks', 'POST', payload);
              showToast('success', `Webhook “${name}” created`, 'Active immediately for matching security events.');
            }
            closeModal();
            await Promise.all([fetchWebhooks(), fetchAuditLogs(true)]);
          } catch (err) {
            showToast('error', isEdit ? 'Update webhook failed' : 'Create webhook failed', err.message);
            submitBtn.disabled = false;
          }
        },
      },
      modalHeaderEl(
        [iconSvg('webhook', 16, 'text-emerald-400'), isEdit ? `Edit Webhook · ${existingWebhook.name}` : 'New Outbound Webhook'],
        ['Deliver confirmed security events over HTTPS with optional RFC 2104 HMAC-SHA256 signing (X-SOC-Signature: sha256=…).']
      ),
      el(
        'div',
        { className: 'form-grid-2' },
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Name *'), nameIn),
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Min Severity'), minSevSel)
      ),
      el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Destination URL *'), urlIn),
      el(
        'div',
        { className: 'field' },
        el('label', { className: 'field-label' }, 'Event Types (comma-separated, optional)'),
        eventTypesIn,
        suggestionChips
      ),
      el(
        'div',
        { className: 'field' },
        el('label', { className: 'field-label' }, 'HMAC Signing Secret'),
        secretIn,
        clearSecretCb
          ? el('label', { className: 'checkbox-pill', style: { alignSelf: 'flex-start', marginTop: '4px' } }, clearSecretCb, 'Clear existing signing secret')
          : null
      ),
      el('label', { className: 'checkbox-pill', style: { alignSelf: 'flex-start' } }, enabledCb, 'Enabled for live alert delivery'),
      el(
        'div',
        { className: 'soc-modal-footer' },
        el('button', { type: 'button', className: 'btn btn-ghost', onClick: closeModal }, 'CANCEL'),
        submitBtn
      )
    );

    wrapModalBox('', [form]);
    nameIn.focus();
  }

  async function testWebhookDelivery(webhook, btn) {
    if (btn) btn.disabled = true;
    try {
      const res = await apiSend(`/api/webhooks/${encodeURIComponent(webhook.id)}/test`, 'POST', {});
      const status =
        res && res.status !== undefined && res.status !== null
          ? res.status
          : res && res.statusCode !== undefined && res.statusCode !== null
            ? res.statusCode
            : res && res.webhook
              ? res.webhook.lastStatus
              : null;
      const errMsg = (res && res.error) || (res && res.webhook && res.webhook.lastError) || null;
      const ok = res && res.ok !== undefined ? Boolean(res.ok) : status !== null && status >= 200 && status < 300 && !errMsg;
      if (ok) {
        showToast('success', `Test delivered · ${webhook.name}`, status !== null ? `HTTP ${status}` : 'Endpoint acknowledged test payload.');
      } else {
        showToast('error', `Test failed · ${webhook.name}`, errMsg || (status !== null ? `HTTP ${status}` : 'Delivery failed'));
      }
      await Promise.all([fetchWebhooks(), fetchAuditLogs(true)]);
    } catch (err) {
      showToast('error', `Test failed · ${webhook.name}`, err.message);
      if (btn) btn.disabled = false;
    }
  }

  function mountOpsTab() {
    // Webhooks container
    const webhooksCountSpan = el('span', { className: 'mono text-zinc-500', style: { fontSize: '10px' } }, '0 configured');
    const webhooksBody = el('div');

    const webhooksPanel = el(
      'div',
      { className: 'panel' },
      el(
        'div',
        { className: 'panel-header' },
        iconSvg('webhook', 15, 'text-emerald-400'),
        el('div', { className: 'section-label' }, 'Outbound Alert Webhooks'),
        webhooksCountSpan,
        el(
          'button',
          {
            type: 'button',
            className: 'btn btn-emerald btn-xs ml-auto',
            onClick: () => openWebhookFormModal(null),
          },
          iconSvg('plus', 13),
          'NEW WEBHOOK'
        )
      ),
      webhooksBody
    );

    // Retention Maintenance Strip
    const retentionInput = el('input', {
      type: 'number',
      className: 'input input-sm mono',
      min: '1',
      max: '3650',
      step: '1',
      value: '30',
      style: { width: '92px' },
      'aria-label': 'Retention days',
    });
    const pruneReportHost = el('div');
    const pruneBtn = el(
      'button',
      {
        type: 'button',
        className: 'btn btn-amber',
        onClick: () => {
          const days = Number.parseInt(retentionInput.value, 10);
          if (!Number.isInteger(days) || days < 1 || days > 3650) {
            showToast('error', 'Invalid retention window', 'Enter a whole number of days between 1 and 3650.');
            return;
          }
          openConfirmDialog({
            title: `Prune data older than ${days} day${days === 1 ? '' : 's'}?`,
            description:
              'This permanently deletes aged ended tracks, closed (resolved/dismissed) security events along with their evidence artifacts, and aged audit logs older than the selected retention window. Open, acknowledged, and escalated events are preserved.',
            confirmLabel: `PRUNE (> ${days}D)`,
            confirmClass: 'btn-amber',
            onConfirm: async () => {
              const res = await apiSend('/api/maintenance/prune', 'POST', { retentionDays: days });
              const report = (res && res.report) || res || {};
              state.lastPruneReport = {
                retentionDays: days,
                ranAt: new Date().toISOString(),
                endedTracksDeleted: Number(report.endedTracksDeleted) || 0,
                eventsDeleted: Number(report.eventsDeleted) || 0,
                auditLogsDeleted: Number(report.auditLogsDeleted) || 0,
                evidenceCount: Array.isArray(report.evidenceEventIds) ? report.evidenceEventIds.length : 0,
              };
              renderPruneReport();
              showToast(
                'success',
                `Prune completed (> ${days}d)`,
                `${state.lastPruneReport.endedTracksDeleted} tracks · ${state.lastPruneReport.eventsDeleted} events · ${state.lastPruneReport.auditLogsDeleted} audit logs deleted`
              );
              await Promise.all([fetchDashboard(), fetchAuditLogs(true)]);
            },
          });
        },
      },
      iconSvg('database', 13),
      'PRUNE OLD DATA'
    );

    const maintenancePanel = el(
      'div',
      { className: 'panel panel-pad' },
      el(
        'div',
        { className: 'ops-maintenance-strip' },
        el(
          'div',
          { className: 'flex-1', style: { minWidth: '240px' } },
          el(
            'div',
            { className: 'row', style: { gap: '6px' } },
            iconSvg('database', 14, 'text-amber-400'),
            el('span', { className: 'section-label' }, 'Retention Maintenance')
          ),
          el(
            'p',
            { className: 'text-zinc-500', style: { margin: '4px 0 0', fontSize: '12px' } },
            'Purge ended tracks, closed (resolved/dismissed) events + evidence artifacts, and audit logs older than the retention window. Active tracks and open/acknowledged/escalated events remain intact.'
          )
        ),
        el(
          'div',
          { className: 'ops-prune-controls' },
          el('label', { className: 'mono text-zinc-400', style: { fontSize: '11px' } }, 'Retention (days):'),
          retentionInput,
          pruneBtn
        )
      ),
      pruneReportHost
    );

    // Operator Audit Log section
    const resTypeSelect = el(
      'select',
      {
        className: 'select select-sm',
        style: { width: '156px' },
        'aria-label': 'Filter audit log by resource type',
        onChange: (ev) => {
          state.auditFilters.resourceType = ev.target.value;
          state.auditOffset = 0;
          fetchAuditLogs(true);
        },
      },
      el('option', { value: 'all' }, 'all resources'),
      ...AUDIT_RESOURCE_TYPES.map((rt) => el('option', { value: rt }, rt))
    );
    resTypeSelect.value = state.auditFilters.resourceType;

    const actorInput = el('input', {
      type: 'search',
      className: 'input input-sm',
      placeholder: 'Filter by operator actor…',
      value: state.auditFilters.actor,
      'aria-label': 'Filter audit log by actor',
      onInput: (ev) => {
        state.auditFilters.actor = ev.target.value;
        state.auditOffset = 0;
        window.clearTimeout(auditSearchTimer);
        auditSearchTimer = window.setTimeout(() => fetchAuditLogs(true), 240);
      },
    });

    const auditCountSpan = el('span', { className: 'ml-auto mono text-zinc-500', style: { fontSize: '11px' } }, `${state.audit.total} entries`);
    const auditResultsContainer = el('div');

    const auditPanel = el(
      'div',
      { className: 'panel' },
      el(
        'div',
        { className: 'panel-header row-wrap' },
        iconSvg('clipboardCheck', 15, 'text-emerald-400'),
        el('div', { className: 'section-label' }, 'Operator Audit Trail'),
        resTypeSelect,
        el('div', { className: 'search-wrap', style: { maxWidth: '240px' } }, iconSvg('search', 13), actorInput),
        auditCountSpan
      ),
      auditResultsContainer
    );

    opsRefs = {
      webhooksCountSpan,
      webhooksBody,
      retentionInput,
      pruneReportHost,
      resTypeSelect,
      actorInput,
      auditCountSpan,
      auditResultsContainer,
    };

    clear(mainEl);
    mainEl.appendChild(el('div', { className: 'stack-md animate-fade-in' }, webhooksPanel, maintenancePanel, auditPanel));
    renderWebhooksSection();
    renderPruneReport();
    renderAuditResults();
  }

  function renderWebhooksSection() {
    if (!opsRefs) return;
    const list = state.webhooks || [];
    opsRefs.webhooksCountSpan.textContent = `${list.length} configured`;
    clear(opsRefs.webhooksBody);

    if (!state.webhooksLoaded) {
      opsRefs.webhooksBody.appendChild(
        el('div', { className: 'panel-pad' }, el('div', { className: 'skeleton', style: { height: '72px' } }))
      );
      return;
    }

    if (list.length === 0) {
      opsRefs.webhooksBody.appendChild(
        el(
          'div',
          { className: 'panel-pad' },
          emptyStateEl('webhook', 'No outbound webhooks configured', 'Add an HTTPS endpoint to forward confirmed security events to SIEM, PagerDuty, or incident tooling.')
        )
      );
      return;
    }

    const tbody = el('tbody');
    for (const w of list) {
      const deliveredAt = w.lastTriggered || w.lastDeliveredAt || null;
      const evTypes = Array.isArray(w.eventTypes) ? w.eventTypes : [];
      const toggleBtn = el(
        'button',
        {
          type: 'button',
          role: 'switch',
          'aria-checked': w.enabled ? 'true' : 'false',
          'aria-label': `Toggle webhook ${w.name}`,
          className: `switch${w.enabled ? ' is-checked' : ''}`,
          onClick: async () => {
            toggleBtn.disabled = true;
            try {
              await apiSend(`/api/webhooks/${encodeURIComponent(w.id)}`, 'PATCH', { enabled: !w.enabled });
              showToast('success', `${w.name} ${!w.enabled ? 'enabled' : 'disabled'}`);
              await Promise.all([fetchWebhooks(), fetchAuditLogs(true)]);
            } catch (err) {
              showToast('error', 'Webhook toggle failed', err.message);
              toggleBtn.disabled = false;
            }
          },
        },
        el('span', { className: 'switch-thumb' })
      );

      const testBtn = el(
        'button',
        {
          type: 'button',
          className: 'btn btn-ghost btn-xs',
          title: 'Send test webhook delivery',
          onClick: () => testWebhookDelivery(w, testBtn),
        },
        iconSvg('send', 12),
        'TEST'
      );

      const statusNum = w.lastStatus !== null && w.lastStatus !== undefined ? Number(w.lastStatus) : null;
      const statusBadgeNode =
        statusNum !== null && !Number.isNaN(statusNum)
          ? badgeEl(`HTTP ${statusNum}`, statusNum >= 200 && statusNum < 300 ? 'badge--emerald badge-sm' : 'badge--red badge-sm')
          : el('span', { className: 'mono text-zinc-600', style: { fontSize: '10px' } }, 'never');

      const deliveryMeta = [];
      if (w.deliveryCount !== undefined && w.deliveryCount !== null) {
        deliveryMeta.push(`${w.deliveryCount} sent`);
      }
      if (w.failureCount !== undefined && w.failureCount !== null && Number(w.failureCount) > 0) {
        deliveryMeta.push(`${w.failureCount} failed`);
      }

      tbody.appendChild(
        el(
          'tr',
          null,
          el(
            'td',
            null,
            el('div', { className: 'mono text-zinc-100', style: { fontSize: '12px', fontWeight: '600' } }, w.name),
            el(
              'div',
              { className: 'row-wrap', style: { gap: '4px', marginTop: '4px' } },
              w.hasSecret
                ? el('span', { className: 'badge badge--emerald badge-sm', title: 'HMAC-SHA256 signing secret configured' }, iconSvg('lock', 10), 'HMAC')
                : badgeEl('UNSIGNED', 'badge--muted badge-sm'),
              evTypes.length === 0
                ? el('span', { className: 'mono text-zinc-600', style: { fontSize: '9px' } }, 'all types')
                : evTypes.slice(0, 2).map((t) => el('span', { className: 'code-chip', style: { fontSize: '9px' } }, t)),
              evTypes.length > 2 ? el('span', { className: 'mono text-zinc-600', style: { fontSize: '9px' } }, `+${evTypes.length - 2}`) : null
            )
          ),
          el('td', null, el('div', { className: 'webhook-url-cell truncate', title: w.url }, w.url)),
          el('td', null, severityBadge(w.minSeverity)),
          el(
            'td',
            null,
            el(
              'div',
              { className: 'stack-sm', style: { gap: '3px' } },
              el(
                'div',
                { className: 'row-wrap', style: { gap: '6px' } },
                statusBadgeNode,
                deliveredAt
                  ? el('span', { className: 'mono text-zinc-500', style: { fontSize: '10px' }, title: formatTimestamp(deliveredAt) }, timeAgo(deliveredAt))
                  : null
              ),
              w.lastError ? el('div', { className: 'webhook-err-text truncate', title: w.lastError }, w.lastError) : null,
              deliveryMeta.length > 0 ? el('div', { className: 'mono text-zinc-600', style: { fontSize: '9px' } }, deliveryMeta.join(' · ')) : null
            )
          ),
          el('td', null, toggleBtn),
          el(
            'td',
            { style: { textAlign: 'right', whiteSpace: 'nowrap' } },
            el(
              'div',
              { className: 'row', style: { justifyContent: 'flex-end', gap: '4px' } },
              testBtn,
              el(
                'button',
                {
                  type: 'button',
                  className: 'icon-btn',
                  title: `Edit ${w.name}`,
                  'aria-label': `Edit webhook ${w.name}`,
                  onClick: () => openWebhookFormModal(w),
                },
                iconSvg('edit', 13)
              ),
              el(
                'button',
                {
                  type: 'button',
                  className: 'icon-btn icon-btn--danger',
                  title: `Delete ${w.name}`,
                  'aria-label': `Delete webhook ${w.name}`,
                  onClick: () =>
                    openConfirmDialog({
                      title: `Delete webhook “${w.name}”?`,
                      description: 'Outbound alert notifications will no longer be delivered to this endpoint. This cannot be undone.',
                      confirmLabel: 'DELETE WEBHOOK',
                      confirmClass: 'btn-red',
                      onConfirm: async () => {
                        await apiSend(`/api/webhooks/${encodeURIComponent(w.id)}`, 'DELETE');
                        showToast('success', `Webhook “${w.name}” deleted`);
                        await Promise.all([fetchWebhooks(), fetchAuditLogs(true)]);
                      },
                    }),
                },
                iconSvg('trash', 13)
              )
            )
          )
        )
      );
    }

    opsRefs.webhooksBody.appendChild(
      el(
        'div',
        { className: 'table-scroll soc-scroll' },
        el(
          'table',
          { className: 'soc-table' },
          el('thead', null, el('tr', null, ...['WEBHOOK', 'ENDPOINT', 'MIN SEV', 'LAST DELIVERY', 'ENABLED', 'ACTIONS'].map((h) => el('th', null, h)))),
          tbody
        )
      )
    );
  }

  function renderPruneReport() {
    if (!opsRefs) return;
    clear(opsRefs.pruneReportHost);
    const r = state.lastPruneReport;
    if (!r) return;
    opsRefs.pruneReportHost.appendChild(
      el(
        'div',
        { className: 'prune-report-bar' },
        el('span', { className: 'section-label' }, `Last prune (> ${r.retentionDays}d)`),
        badgeEl(`${r.endedTracksDeleted} ended tracks`, 'badge--teal'),
        badgeEl(`${r.eventsDeleted} closed events`, 'badge--amber'),
        badgeEl(`${r.auditLogsDeleted} audit logs`, 'badge--zinc'),
        r.evidenceCount > 0 ? badgeEl(`${r.evidenceCount} evidence dirs`, 'badge--muted') : null,
        el('span', { className: 'ml-auto mono text-zinc-500', style: { fontSize: '10px' } }, formatTimestamp(r.ranAt))
      )
    );
  }

  function renderAuditResults() {
    if (!opsRefs) return;
    const { total, items } = state.audit;
    opsRefs.auditCountSpan.textContent = `${total} entr${total === 1 ? 'y' : 'ies'}`;

    const tbody = el('tbody');
    if (!state.auditLoaded && state.auditLoading) {
      for (let i = 0; i < 5; i++) {
        tbody.appendChild(el('tr', null, el('td', { colSpan: 6 }, el('div', { className: 'skeleton', style: { height: '18px' } }))));
      }
    } else if (items.length === 0) {
      tbody.appendChild(
        el(
          'tr',
          null,
          el(
            'td',
            { colSpan: 6, style: { padding: '20px' } },
            emptyStateEl('clipboardCheck', 'No audit log entries match the current filters', 'Operator mutations (cameras, events, rules, models, webhooks, pruning) are logged automatically.')
          )
        )
      );
    } else {
      for (const a of items) {
        const resCls = AUDIT_RESOURCE_BADGE[String(a.resourceType || '').toLowerCase()] || 'badge--zinc';
        tbody.appendChild(
          el(
            'tr',
            null,
            el('td', { className: 'mono text-zinc-500', style: { whiteSpace: 'nowrap', fontSize: '10px' }, title: formatTimestamp(a.ts) }, timeAgo(a.ts)),
            el('td', { className: 'mono text-zinc-200', style: { whiteSpace: 'nowrap', fontSize: '11px' } }, a.actor || '—'),
            el('td', null, el('code', { className: 'code-chip' }, a.action || '—')),
            el('td', null, badgeEl(String(a.resourceType || '—').toUpperCase(), `${resCls} badge-sm`)),
            el('td', { className: 'mono text-zinc-300', style: { whiteSpace: 'nowrap', fontSize: '11px' } }, a.resourceId || '—'),
            el('td', { className: 'text-zinc-400', style: { fontSize: '12px', maxWidth: '380px' } }, a.detail || '—')
          )
        );
      }
    }

    const table = el(
      'table',
      { className: 'soc-table' },
      el('thead', null, el('tr', null, ...['TIME', 'ACTOR', 'ACTION', 'RESOURCE', 'RESOURCE ID', 'DETAIL'].map((h) => el('th', null, h)))),
      tbody
    );

    const pageStart = total === 0 ? 0 : state.auditOffset + 1;
    const pageEnd = Math.min(state.auditOffset + AUDIT_LIMIT, total);

    const footer = el(
      'div',
      { className: 'table-footer' },
      el(
        'span',
        { className: 'mono text-zinc-500', style: { fontSize: '10px' } },
        total === 0 ? 'no audit entries' : `showing ${pageStart}–${pageEnd} of ${total} · limit ${AUDIT_LIMIT}`
      ),
      el(
        'div',
        { className: 'row', style: { gap: '6px' } },
        el(
          'button',
          {
            type: 'button',
            className: 'btn btn-ghost btn-xs',
            disabled: state.auditOffset === 0,
            onClick: () => {
              state.auditOffset = Math.max(0, state.auditOffset - AUDIT_LIMIT);
              fetchAuditLogs(true);
            },
          },
          iconSvg('chevronLeft', 12),
          'PREV'
        ),
        el(
          'button',
          {
            type: 'button',
            className: 'btn btn-ghost btn-xs',
            disabled: pageEnd >= total,
            onClick: () => {
              state.auditOffset += AUDIT_LIMIT;
              fetchAuditLogs(true);
            },
          },
          'NEXT',
          iconSvg('chevronRight', 12)
        )
      )
    );

    clear(opsRefs.auditResultsContainer);
    opsRefs.auditResultsContainer.appendChild(el('div', { className: 'table-scroll soc-scroll' }, table));
    opsRefs.auditResultsContainer.appendChild(footer);
  }

  // ─── Modal System ───────────────────────────────────────────────────────

  function closeModal() {
    state.activeModal = null;
    state.modalData = null;
    state.modalLoading = false;
    state.modalError = null;
    modalLiveRefs = null;
    clear(modalRoot);
    modalRoot.hidden = true;
  }

  function closeConfirmDialog() {
    state.confirmOpen = false;
    clear(confirmRoot);
    confirmRoot.hidden = true;
  }

  function openConfirmDialog({ title, description, confirmLabel = 'CONFIRM', confirmClass = 'btn-red', onConfirm }) {
    state.confirmOpen = true;
    const confirmBtn = el(
      'button',
      {
        type: 'button',
        className: `btn ${confirmClass}`,
        onClick: async () => {
          confirmBtn.disabled = true;
          try {
            await onConfirm();
            closeConfirmDialog();
          } catch (err) {
            showToast('error', 'Action failed', err.message);
            confirmBtn.disabled = false;
          }
        },
      },
      confirmLabel
    );

    const dialog = el(
      'div',
      { className: 'soc-modal soc-modal--sm soc-scroll', role: 'alertdialog', 'aria-modal': 'true' },
      el('h3', { className: 'soc-modal-title' }, title),
      el('p', { className: 'soc-modal-desc', style: { marginTop: '8px', lineHeight: '1.55', color: 'var(--zinc-400)' } }, description),
      el(
        'div',
        { className: 'soc-modal-footer' },
        el('button', { type: 'button', className: 'btn btn-ghost', onClick: closeConfirmDialog }, 'CANCEL'),
        confirmBtn
      )
    );

    clear(confirmRoot);
    confirmRoot.appendChild(dialog);
    confirmRoot.hidden = false;
  }

  function wrapModalBox(sizeClass, contentNodes) {
    const dialog = el('div', { className: `soc-modal ${sizeClass || ''} soc-scroll`, role: 'dialog', 'aria-modal': 'true' }, ...contentNodes);
    clear(modalRoot);
    modalRoot.appendChild(dialog);
    modalRoot.hidden = false;
  }

  function modalHeaderEl(titleChildren, descChildren) {
    return el(
      'div',
      { className: 'soc-modal-header' },
      el(
        'div',
        { className: 'flex-1' },
        el('h3', { className: 'soc-modal-title' }, ...titleChildren),
        descChildren ? el('div', { className: 'soc-modal-desc' }, ...descChildren) : null
      ),
      el('button', { type: 'button', className: 'icon-btn', 'aria-label': 'Close dialog', onClick: closeModal }, iconSvg('x', 16))
    );
  }

  function renderModalShell() {
    const m = state.activeModal;
    if (!m) return;
    if (state.modalLoading) {
      wrapModalBox(m.type === 'event' ? 'soc-modal--lg' : '', [
        modalHeaderEl(['Loading…'], null),
        el('div', { className: 'stack-md' }, el('div', { className: 'skeleton', style: { height: '240px' } }), el('div', { className: 'skeleton', style: { height: '90px' } })),
      ]);
      return;
    }
    if (state.modalError) {
      wrapModalBox('', [
        modalHeaderEl(['Error loading details'], null),
        emptyStateEl('alertTriangle', 'Request failed', state.modalError),
        el('div', { className: 'soc-modal-footer' }, el('button', { type: 'button', className: 'btn btn-ghost', onClick: closeModal }, 'CLOSE')),
      ]);
      return;
    }
    if (m.type === 'event') buildEventModal();
    else if (m.type === 'camera') buildCameraModal();
    else if (m.type === 'track') buildTrackModal();
  }

  function updateLiveModal() {
    const m = state.activeModal;
    if (!m || !state.modalData) return;
    if (!modalLiveRefs || modalLiveRefs.key !== `${m.type}:${m.id}`) {
      renderModalShell();
      return;
    }
    if (m.type === 'event') refreshEventModalLive();
    else if (m.type === 'camera') refreshCameraModalLive();
    else if (m.type === 'track') refreshTrackModalLive();
  }

  // ─── Event Detail Modal ─────────────────────────────────────────────────

  function openEventModal(eventId) {
    state.activeModal = { type: 'event', id: eventId };
    state.modalData = null;
    state.modalLoading = true;
    state.modalError = null;
    modalLiveRefs = null;
    renderModalShell();
    fetchActiveModalData(false);
  }

  function buildEventModal() {
    const data = state.modalData;
    const event = data && data.event;
    if (!event) return;

    const headerSlot = el('div');
    const evidenceSlot = el('div', { className: 'stack-sm' });
    const summarySlot = el('div', { className: 'sub-box text-zinc-200', style: { fontSize: '13px', lineHeight: '1.6' } });
    const metaSlot = el('div', { className: 'sub-box meta-grid-6' });
    const trailSlot = el('div', { className: 'stack-sm' });
    const ackSlot = el('div');
    const actionsRow = el('div', { className: 'row-wrap' });
    const savedNotesHint = el('div', { className: 'mono text-zinc-500', style: { fontSize: '10px' } });
    const relatedSlot = el('div', { className: 'stack-sm' });

    const notesInput = el('textarea', {
      className: 'textarea mono',
      placeholder: 'Operator notes — context, disposition, follow-up… (saved with next action or Save Notes)',
      value: event.notes || '',
      style: { fontSize: '12px' },
    });

    async function submitEventPatch(payload, toastTitle, clearInput = false) {
      try {
        await apiSend(`/api/events/${encodeURIComponent(event.id)}`, 'PATCH', payload);
        if (clearInput) notesInput.value = '';
        showToast('success', toastTitle, 'Operator action recorded.');
        await refreshRelevantAfterMutation();
      } catch (err) {
        showToast('error', 'Action failed', err.message);
      }
    }

    const notesControls = el(
      'div',
      { className: 'stack-sm', style: { gap: '10px' } },
      el('div', { className: 'section-label' }, 'Operator actions'),
      notesInput,
      actionsRow,
      savedNotesHint
    );

    modalLiveRefs = {
      key: `event:${event.id}`,
      headerSlot,
      evidenceSlot,
      summarySlot,
      metaSlot,
      trailSlot,
      ackSlot,
      actionsRow,
      savedNotesHint,
      relatedSlot,
      notesInput,
      submitEventPatch,
    };

    wrapModalBox('soc-modal--lg', [
      el(
        'div',
        { className: 'stack-md' },
        headerSlot,
        evidenceSlot,
        summarySlot,
        metaSlot,
        trailSlot,
        ackSlot,
        el('hr', { className: 'hr' }),
        notesControls,
        relatedSlot
      ),
    ]);
    refreshEventModalLive();
  }

  function refreshEventModalLive() {
    const refs = modalLiveRefs;
    const data = state.modalData;
    if (!refs || !data || !data.event) return;
    const e = data.event;
    const cam = data.camera;
    const related = Array.isArray(data.related) ? data.related : [];
    const ev = e.evidence || { snapshot: null, clip: null, artifacts: [], detections: [], trail: [] };

    clear(refs.headerSlot);
    refs.headerSlot.appendChild(
      modalHeaderEl(
        [
          iconSvg(eventIconName(e.type), 16, 'text-zinc-400'),
          el('span', { className: 'text-zinc-100' }, e.id),
          severityBadge(e.severity),
          statusBadge(e.status),
        ],
        [
          el(
            'div',
            { className: 'row-wrap', style: { gap: '4px 12px' } },
            el('span', { className: 'mono' }, formatTimestamp(e.timestamp)),
            el('span', null, timeAgo(e.timestamp)),
            el('span', { className: 'text-zinc-400' }, `${e.cameraId}${cam && cam.name ? ` — ${cam.name}` : ''}${cam && cam.location ? ` · ${cam.location}` : ''}`),
            el('span', { style: { textTransform: 'uppercase', letterSpacing: '0.08em' } }, String(e.type || '').replace(/_/g, ' '))
          ),
        ]
      )
    );

    clear(refs.evidenceSlot);
    refs.evidenceSlot.appendChild(el('div', { className: 'section-label' }, 'Evidence snapshot · detections & zones'));
    refs.evidenceSlot.appendChild(
      snapshotFrameEl({
        url: resolveEventSnapshot(e),
        alt: `Evidence snapshot for ${e.id}`,
        emptyText: 'no snapshot available',
        zones: cam && Array.isArray(cam.zones) ? cam.zones : [],
        detections: Array.isArray(ev.detections) ? ev.detections : [],
        bordered: true,
      })
    );
    if (Array.isArray(ev.artifacts) && ev.artifacts.length > 0) {
      refs.evidenceSlot.appendChild(el('div', { className: 'row-wrap', style: { gap: '6px' } }, ...ev.artifacts.map(artifactChipEl)));
    }

    refs.summarySlot.textContent = e.summary || '—';

    clear(refs.metaSlot);
    refs.metaSlot.append(
      metaCellEl('Model', e.model || '—'),
      metaCellEl('Rule', e.ruleId || 'manual'),
      metaCellEl('Zone', e.zone || '—'),
      metaCellEl('Frames', `${e.framesConfirmed} confirmed`),
      metaCellEl('Person trk', e.personTrack !== null && e.personTrack !== undefined ? `#${e.personTrack}` : '—'),
      metaCellEl('Confidence', pct(e.confidence, 1)),
      metaCellEl('Object', objectChip(e.object) || '—', false),
      el('div', { style: { gridColumn: 'span 2', minWidth: '0' } }, metaCellEl('Evidence clip', ev.clip || '—'))
    );

    clear(refs.trailSlot);
    refs.trailSlot.appendChild(el('div', { className: 'section-label' }, 'Movement trail · normalized frame space'));
    refs.trailSlot.appendChild(
      trailSvgEl(ev.trail || [], {
        color: e.severity === 'critical' ? '#ef4444' : e.severity === 'high' ? '#f59e0b' : '#10b981',
        tall: false,
      })
    );

    clear(refs.ackSlot);
    if ((e.status === 'acknowledged' || e.status === 'resolved') && e.acknowledgedBy) {
      refs.ackSlot.appendChild(
        el(
          'div',
          { className: 'callout-emerald' },
          'Acknowledged by ',
          el('span', { className: 'mono' }, e.acknowledgedBy),
          e.acknowledgedAt ? ` · ${formatTimestamp(e.acknowledgedAt)}` : ''
        )
      );
    }

    clear(refs.actionsRow);
    for (const act of OPERATOR_ACTIONS) {
      refs.actionsRow.appendChild(
        el(
          'button',
          {
            type: 'button',
            className: `btn ${act.cls}`,
            disabled: e.status === act.status,
            title: e.status === act.status ? `Already ${act.status}` : undefined,
            onClick: () => {
              const trimmed = refs.notesInput.value.trim();
              refs.submitEventPatch({ status: act.status, notes: trimmed ? trimmed : null }, `${e.id} → ${act.status}`);
            },
          },
          act.label
        )
      );
    }
    refs.actionsRow.appendChild(
      el(
        'button',
        {
          type: 'button',
          className: 'btn btn-ghost ml-auto',
          onClick: () => {
            const trimmed = refs.notesInput.value.trim();
            refs.submitEventPatch({ notes: trimmed ? trimmed : null }, `${e.id} · notes updated`);
          },
        },
        'SAVE NOTES'
      )
    );
    if (e.notes) {
      refs.actionsRow.appendChild(
        el(
          'button',
          {
            type: 'button',
            className: 'btn btn-red btn-xs',
            onClick: () => refs.submitEventPatch({ notes: null }, `${e.id} · notes cleared`, true),
          },
          'CLEAR NOTES'
        )
      );
    }

    refs.savedNotesHint.textContent = e.notes
      ? `saved notes: “${e.notes.slice(0, 90)}${e.notes.length > 90 ? '…' : ''}”`
      : 'no saved operator notes';

    clear(refs.relatedSlot);
    if (related.length > 0) {
      refs.relatedSlot.appendChild(el('div', { className: 'section-label' }, 'Related events · same camera'));
      for (const r of related.slice(0, 4)) {
        const barColor = SEVERITY_META[severityOf(r.severity)].hex;
        refs.relatedSlot.appendChild(
          el(
            'button',
            { type: 'button', className: 'high-row', onClick: () => openEventModal(r.id) },
            el('span', { style: { width: '3px', height: '16px', borderRadius: '9999px', backgroundColor: barColor, flexShrink: '0' } }),
            el('span', { className: 'mono text-zinc-500', style: { fontSize: '10px' } }, r.id),
            el('span', { className: 'flex-1 truncate text-zinc-300', style: { fontSize: '12px' } }, r.summary),
            el('span', { className: 'mono text-zinc-600', style: { fontSize: '10px' } }, timeAgo(r.timestamp))
          )
        );
      }
    }
  }

  // ─── Camera Detail Modal ────────────────────────────────────────────────

  function openCameraModal(cameraId) {
    state.activeModal = { type: 'camera', id: cameraId };
    state.modalData = null;
    state.modalLoading = true;
    state.modalError = null;
    modalLiveRefs = null;
    renderModalShell();
    fetchActiveModalData(false);
  }

  function buildCameraModal() {
    const data = state.modalData;
    const cam = data && data.camera;
    if (!cam) return;

    const headerSlot = el('div');
    const viewLabel = el('div', { className: 'section-label' }, 'Live view · zones & active tracks');
    const frameEl = el('div', { className: 'scanlines video-frame video-frame--bordered' });
    const mediaHost = el('div', { style: { width: '100%', height: '100%' } });
    const savedZonesHost = el('div', { className: 'overlay-layer' });
    const tracksHost = el('div', { className: 'overlay-layer' });
    const livePill = el(
      'span',
      {
        className: 'row mono text-emerald-400',
        style: {
          position: 'absolute',
          right: '6px',
          top: '6px',
          zIndex: '11',
          background: 'rgba(0,0,0,0.72)',
          borderRadius: '4px',
          padding: '2px 6px',
          fontSize: '9px',
          gap: '4px',
        },
      },
      el('span', { className: 'soc-dot soc-dot--emerald animate-soc-dot', style: { width: '6px', height: '6px' } }),
      'LIVE'
    );
    const drawOverlayHost = el('div', { className: 'poly-draw-overlay', hidden: true });
    frameEl.append(mediaHost, savedZonesHost, tracksHost, livePill, drawOverlayHost);

    const zoneLegendSlot = el('div', { className: 'row-wrap', style: { gap: '6px' } });
    const viewSlot = el('div', { className: 'stack-sm' }, viewLabel, frameEl, zoneLegendSlot);

    const zonesListSlot = el('div', { className: 'stack-sm', style: { gap: '5px' } });
    const zonesCountLabel = el('span', { className: 'mono text-zinc-600', style: { fontSize: '10px' } });
    const metaSlot = el('div', { className: 'meta-grid-3 mono', style: { fontSize: '11px' } });
    const recentSlot = el('div', { className: 'stack-sm' });

    const polyDraft = {
      active: false,
      points: [],
      hoverPoint: null,
    };

    async function patchCamera(body, msg) {
      try {
        await apiSend(`/api/cameras/${encodeURIComponent(cam.id)}`, 'PATCH', body);
        showToast('success', msg);
        await refreshRelevantAfterMutation();
        return true;
      } catch (err) {
        showToast('error', 'Camera update failed', err.message);
        refreshCameraModalLive();
        return false;
      }
    }

    const statusSelect = el(
      'select',
      {
        className: 'select select-sm',
        style: { width: '132px' },
        onChange: (ev) => patchCamera({ status: ev.target.value }, `Camera set to ${ev.target.value}`),
      },
      el('option', { value: 'online' }, 'online'),
      el('option', { value: 'degraded' }, 'degraded'),
      el('option', { value: 'offline' }, 'offline')
    );

    const tierSelect = el(
      'select',
      {
        className: 'select select-sm',
        style: { width: '164px' },
        onChange: (ev) => patchCamera({ modelTier: ev.target.value }, `Model tier → ${ev.target.value}`),
      },
      ...MODEL_TIERS.map((t) => el('option', { value: t }, t))
    );

    const deleteCamBtn = el(
      'button',
      {
        type: 'button',
        className: 'btn btn-red ml-auto',
        onClick: () =>
          openConfirmDialog({
            title: `Delete camera ${cam.id}?`,
            description: 'This removes the camera configuration and marks its active/escalated tracks as ended. Historical events remain archived.',
            confirmLabel: 'DELETE CAMERA',
            confirmClass: 'btn-red',
            onConfirm: async () => {
              await apiSend(`/api/cameras/${encodeURIComponent(cam.id)}`, 'DELETE');
              showToast('success', `Camera ${cam.id} deleted`);
              closeModal();
              await Promise.all([fetchCameras(), fetchDashboard()]);
            },
          }),
      },
      iconSvg('trash', 13),
      'DELETE CAMERA'
    );

    // Shared zone name + type inputs (used by both Draw Polygon and Quick Rectangle)
    const zNameInput = el('input', { type: 'text', className: 'input input-sm', value: 'New Restricted Zone', placeholder: 'Zone name', maxlength: '80' });
    const zTypeSelect = el(
      'select',
      {
        className: 'select select-sm',
        style: { width: '112px' },
        onChange: () => renderPolyDraftUi(),
      },
      el('option', { value: 'restricted' }, 'restricted'),
      el('option', { value: 'flow' }, 'flow'),
      el('option', { value: 'public' }, 'public')
    );

    // Interactive polygon controls
    const polyToolbar = el('div', { className: 'poly-draw-toolbar' });
    const polyCoordsStrip = el('div', { className: 'poly-coords-strip soc-scroll' });
    const polyCountBadge = el('span', { className: 'mono text-zinc-400', style: { fontSize: '10px' } }, '0 pts');

    const drawToggleBtn = el(
      'button',
      {
        type: 'button',
        className: 'btn btn-ghost btn-xs',
        'aria-pressed': 'false',
        onClick: () => {
          polyDraft.active = !polyDraft.active;
          if (!polyDraft.active) polyDraft.hoverPoint = null;
          renderPolyDraftUi();
        },
      },
      iconSvg('polygon', 13),
      'Draw Polygon'
    );

    const undoPointBtn = el(
      'button',
      {
        type: 'button',
        className: 'btn btn-ghost btn-xs',
        disabled: true,
        onClick: () => {
          if (polyDraft.points.length === 0) return;
          polyDraft.points.pop();
          renderPolyDraftUi();
        },
      },
      iconSvg('undo', 12),
      'Undo point'
    );

    const clearPolyBtn = el(
      'button',
      {
        type: 'button',
        className: 'btn btn-ghost btn-xs',
        disabled: true,
        onClick: () => {
          polyDraft.points = [];
          polyDraft.hoverPoint = null;
          renderPolyDraftUi();
        },
      },
      iconSvg('x', 12),
      'Clear'
    );

    const savePolyBtn = el(
      'button',
      {
        type: 'button',
        className: 'btn btn-emerald btn-xs',
        disabled: true,
        onClick: async () => {
          const latestCam = state.modalData && state.modalData.camera;
          if (!latestCam) return;
          if (polyDraft.points.length < 3) {
            showToast('error', 'Polygon needs at least 3 vertices');
            return;
          }
          const clamped = polyDraft.points.map(([px, py]) => [
            Math.round(clamp01(Number(px)) * 10000) / 10000,
            Math.round(clamp01(Number(py)) * 10000) / 10000,
          ]);
          if (polygonArea(clamped) <= 1e-6) {
            showToast('error', 'Polygon must have non-zero area');
            return;
          }
          const name = zNameInput.value.trim() || 'Polygon Zone';
          if (name.length > 80) {
            showToast('error', 'Zone name must be 80 characters or fewer');
            return;
          }
          const zType = zTypeSelect.value || 'restricted';
          const zone = {
            id: `zone-${Date.now()}`,
            name,
            type: zType,
            color: (ZONE_META[zType] && ZONE_META[zType].color) || '#ef4444',
            polygon: clamped,
          };
          const currentZones = Array.isArray(latestCam.zones) ? latestCam.zones : [];
          savePolyBtn.disabled = true;
          const ok = await patchCamera({ zones: [...currentZones, zone] }, `Polygon zone “${zone.name}” saved (${clamped.length} pts)`);
          if (ok) {
            polyDraft.points = [];
            polyDraft.hoverPoint = null;
            polyDraft.active = false;
          }
          renderPolyDraftUi();
        },
      },
      iconSvg('plus', 12),
      'Save Polygon'
    );

    polyToolbar.append(drawToggleBtn, polyCountBadge, undoPointBtn, clearPolyBtn, savePolyBtn);

    function renderPolyDraftUi() {
      const zType = zTypeSelect.value || 'restricted';
      const color = (ZONE_META[zType] && ZONE_META[zType].color) || '#ef4444';
      const pts = polyDraft.points;
      const isDrawing = polyDraft.active;

      frameEl.classList.toggle('is-drawing', isDrawing);
      viewLabel.textContent = isDrawing
        ? 'Live view · DRAW POLYGON MODE (click frame to place normalized vertices)'
        : 'Live view · zones & active tracks';

      drawToggleBtn.className = `btn btn-xs ${isDrawing ? 'btn-emerald' : 'btn-ghost'}`;
      drawToggleBtn.setAttribute('aria-pressed', isDrawing ? 'true' : 'false');
      drawToggleBtn.replaceChildren(iconSvg('polygon', 13), isDrawing ? 'Exit Draw Mode' : 'Draw Polygon');

      polyToolbar.classList.toggle('is-active', isDrawing);
      polyCountBadge.textContent =
        pts.length >= 3 ? `${pts.length} pts · ready` : `${pts.length} pt${pts.length === 1 ? '' : 's'} (min 3)`;
      undoPointBtn.disabled = pts.length === 0;
      clearPolyBtn.disabled = pts.length === 0;
      savePolyBtn.disabled = pts.length < 3;

      clear(polyCoordsStrip);
      if (pts.length > 0) {
        pts.forEach((p, idx) => {
          polyCoordsStrip.appendChild(
            el('span', { className: 'code-chip', style: { fontSize: '9px' } }, `${idx + 1}: (${p[0].toFixed(2)}, ${p[1].toFixed(2)})`)
          );
        });
      }

      const showOverlay = isDrawing || pts.length > 0;
      drawOverlayHost.hidden = !showOverlay;
      drawOverlayHost.style.pointerEvents = isDrawing ? 'auto' : 'none';
      clear(drawOverlayHost);
      if (!showOverlay) return;

      const svg = svgEl('svg', { viewBox: '0 0 100 100', preserveAspectRatio: 'none', class: 'poly-draw-svg' });

      if (pts.length >= 3) {
        const polyPts = pts.map((p) => `${(p[0] * 100).toFixed(2)},${(p[1] * 100).toFixed(2)}`).join(' ');
        svg.appendChild(
          svgEl('polygon', {
            points: polyPts,
            fill: `${color}26`,
            stroke: color,
            'stroke-width': '1.6',
            'stroke-dasharray': '4 3',
            'vector-effect': 'non-scaling-stroke',
          })
        );
      } else if (pts.length === 2) {
        const linePts = pts.map((p) => `${(p[0] * 100).toFixed(2)},${(p[1] * 100).toFixed(2)}`).join(' ');
        svg.appendChild(
          svgEl('polyline', {
            points: linePts,
            fill: 'none',
            stroke: color,
            'stroke-width': '1.6',
            'stroke-dasharray': '4 3',
            'vector-effect': 'non-scaling-stroke',
          })
        );
      }

      if (isDrawing && polyDraft.hoverPoint && pts.length > 0) {
        const last = pts[pts.length - 1];
        const hp = polyDraft.hoverPoint;
        svg.appendChild(
          svgEl('line', {
            x1: (last[0] * 100).toFixed(2),
            y1: (last[1] * 100).toFixed(2),
            x2: (hp[0] * 100).toFixed(2),
            y2: (hp[1] * 100).toFixed(2),
            stroke: color,
            'stroke-opacity': '0.85',
            'stroke-width': '1.3',
            'stroke-dasharray': '3 3',
            'vector-effect': 'non-scaling-stroke',
          })
        );
        if (pts.length >= 2) {
          const first = pts[0];
          svg.appendChild(
            svgEl('line', {
              x1: (hp[0] * 100).toFixed(2),
              y1: (hp[1] * 100).toFixed(2),
              x2: (first[0] * 100).toFixed(2),
              y2: (first[1] * 100).toFixed(2),
              stroke: color,
              'stroke-opacity': '0.45',
              'stroke-width': '1.1',
              'stroke-dasharray': '2 3',
              'vector-effect': 'non-scaling-stroke',
            })
          );
        }
      }

      pts.forEach((p, idx) => {
        svg.appendChild(
          svgEl('circle', {
            cx: (p[0] * 100).toFixed(2),
            cy: (p[1] * 100).toFixed(2),
            r: '1.7',
            fill: color,
            stroke: '#fafafa',
            'stroke-width': '0.6',
          })
        );
        svg.appendChild(
          svgEl(
            'text',
            {
              x: Math.min(97, p[0] * 100 + 2).toFixed(2),
              y: Math.max(4, p[1] * 100 - 1.5).toFixed(2),
              fill: '#fafafa',
              'font-size': '3.3',
              'font-family': 'monospace',
            },
            String(idx + 1)
          )
        );
      });

      drawOverlayHost.appendChild(svg);
      if (isDrawing) {
        drawOverlayHost.appendChild(
          el(
            'div',
            { className: 'poly-draw-hud' },
            el('span', { className: 'badge-dot', style: { backgroundColor: color } }),
            `DRAW POLYGON · ${pts.length} pt${pts.length === 1 ? '' : 's'} · click to place vertices`
          )
        );
      }
    }

    drawOverlayHost.addEventListener('click', (ev) => {
      if (!polyDraft.active) return;
      const rect = drawOverlayHost.getBoundingClientRect();
      if (!rect || rect.width <= 0 || rect.height <= 0) return;
      if (polyDraft.points.length >= MAX_POLYGON_VERTICES) {
        showToast('error', `Maximum ${MAX_POLYGON_VERTICES} vertices reached`);
        return;
      }
      const nx = Math.round(clamp01((ev.clientX - rect.left) / rect.width) * 10000) / 10000;
      const ny = Math.round(clamp01((ev.clientY - rect.top) / rect.height) * 10000) / 10000;
      polyDraft.points.push([nx, ny]);
      renderPolyDraftUi();
    });

    drawOverlayHost.addEventListener('mousemove', (ev) => {
      if (!polyDraft.active || polyDraft.points.length === 0) return;
      const rect = drawOverlayHost.getBoundingClientRect();
      if (!rect || rect.width <= 0 || rect.height <= 0) return;
      const nx = Math.round(clamp01((ev.clientX - rect.left) / rect.width) * 10000) / 10000;
      const ny = Math.round(clamp01((ev.clientY - rect.top) / rect.height) * 10000) / 10000;
      polyDraft.hoverPoint = [nx, ny];
      renderPolyDraftUi();
    });

    drawOverlayHost.addEventListener('mouseleave', () => {
      if (!polyDraft.hoverPoint) return;
      polyDraft.hoverPoint = null;
      renderPolyDraftUi();
    });

    // Quick Rectangular fallback inputs (stay mounted across live polls!)
    const zxInput = el('input', { type: 'number', className: 'input input-sm', min: '0', max: '1', step: '0.05', value: '0.35', style: { width: '68px' } });
    const zyInput = el('input', { type: 'number', className: 'input input-sm', min: '0', max: '1', step: '0.05', value: '0.30', style: { width: '68px' } });
    const zwInput = el('input', { type: 'number', className: 'input input-sm', min: '0', max: '1', step: '0.05', value: '0.30', style: { width: '68px' } });
    const zhInput = el('input', { type: 'number', className: 'input input-sm', min: '0', max: '1', step: '0.05', value: '0.35', style: { width: '68px' } });

    const addZoneBtn = el(
      'button',
      {
        type: 'button',
        className: 'btn btn-emerald',
        onClick: () => {
          const latestCam = state.modalData && state.modalData.camera;
          if (!latestCam) return;
          const rawX = Number.parseFloat(zxInput.value);
          const rawY = Number.parseFloat(zyInput.value);
          const rawW = Number.parseFloat(zwInput.value);
          const rawH = Number.parseFloat(zhInput.value);
          if ([rawX, rawY, rawW, rawH].some((n) => Number.isNaN(n))) {
            showToast('error', 'Zone coordinates must be valid numbers');
            return;
          }
          const x = clamp01(rawX);
          const y = clamp01(rawY);
          const w = clamp01(rawW);
          const h = clamp01(rawH);
          const x2 = clamp01(x + w);
          const y2 = clamp01(y + h);
          if (w <= 0 || h <= 0 || x2 <= x || y2 <= y) {
            showToast('error', 'Zone must have non-zero area inside 0..1');
            return;
          }
          const zType = zTypeSelect.value || 'restricted';
          const zone = {
            id: `zone-${Date.now()}`,
            name: zNameInput.value.trim() || 'Restricted Zone',
            type: zType,
            color: (ZONE_META[zType] && ZONE_META[zType].color) || '#ef4444',
            polygon: [
              [x, y],
              [x2, y],
              [x2, y2],
              [x, y2],
            ],
          };
          const currentZones = Array.isArray(latestCam.zones) ? latestCam.zones : [];
          patchCamera({ zones: [...currentZones, zone] }, `Zone “${zone.name}” added`);
        },
      },
      iconSvg('plus', 14),
      'ADD RECT'
    );

    const controlsBox = el(
      'div',
      { className: 'sub-box row-wrap', style: { gap: '12px', alignItems: 'flex-end' } },
      el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Status'), statusSelect),
      el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Model tier'), tierSelect),
      deleteCamBtn
    );

    const zoneEditorBox = el(
      'div',
      { className: 'sub-box stack-sm' },
      el('div', { className: 'row-between' }, el('div', { className: 'section-label' }, 'Zone editor'), zonesCountLabel),
      zonesListSlot,
      el('hr', { className: 'hr' }),
      el(
        'div',
        { className: 'row-wrap', style: { alignItems: 'flex-end', gap: '8px' } },
        el('div', { className: 'field flex-1', style: { minWidth: '160px' } }, el('label', { className: 'field-label' }, 'Zone name'), zNameInput),
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Type'), zTypeSelect)
      ),
      polyToolbar,
      polyCoordsStrip,
      el(
        'div',
        { className: 'row-wrap', style: { alignItems: 'flex-end', gap: '8px', paddingTop: '4px' } },
        el('span', { className: 'section-label', style: { fontSize: '9px', alignSelf: 'center', marginRight: '4px' } }, 'Quick rectangle'),
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'x'), zxInput),
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'y'), zyInput),
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'w'), zwInput),
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'h'), zhInput),
        addZoneBtn
      ),
      el(
        'p',
        { className: 'text-zinc-600', style: { margin: '0', fontSize: '10px' } },
        'Click “Draw Polygon” to place arbitrary normalized [0..1] vertices directly on the camera frame, or use Quick Rectangle inputs.'
      )
    );

    modalLiveRefs = {
      key: `camera:${cam.id}`,
      headerSlot,
      mediaHost,
      lastSnapshotUrl: undefined,
      savedZonesHost,
      tracksHost,
      zoneLegendSlot,
      statusSelect,
      tierSelect,
      zonesListSlot,
      zonesCountLabel,
      metaSlot,
      recentSlot,
      patchCamera,
      renderPolyDraftUi,
    };

    wrapModalBox('', [
      el(
        'div',
        { className: 'stack-md' },
        headerSlot,
        viewSlot,
        controlsBox,
        zoneEditorBox,
        el('div', { className: 'sub-box stack-sm' }, el('div', { className: 'section-label' }, 'Metadata & Worker Telemetry'), metaSlot),
        recentSlot
      ),
    ]);
    refreshCameraModalLive();
    renderPolyDraftUi();
  }

  function refreshCameraModalLive() {
    const refs = modalLiveRefs;
    const data = state.modalData;
    if (!refs || !data || !data.camera) return;
    const cam = data.camera;
    const zones = Array.isArray(cam.zones) ? cam.zones : [];
    const activeTracks = Array.isArray(data.activeTracks) ? data.activeTracks : [];
    const recentEvents = Array.isArray(data.recentEvents) ? data.recentEvents : [];

    clear(refs.headerSlot);
    refs.headerSlot.appendChild(
      modalHeaderEl(
        [
          iconSvg('cctv', 16, 'text-zinc-400'),
          el('span', { className: 'text-zinc-100' }, cam.name),
          el('span', { className: 'text-zinc-500', style: { fontSize: '12px' } }, cam.id),
          cameraStatusBadge(cam.status),
          tierChip(cam.modelTier),
        ],
        [
          el(
            'div',
            { className: 'row', style: { gap: '6px' } },
            iconSvg('mapPin', 12),
            `${cam.location} · heartbeat ${timeAgo(cam.lastHeartbeat)}`
          ),
        ]
      )
    );

    if (document.activeElement !== refs.statusSelect) refs.statusSelect.value = cam.status;
    if (document.activeElement !== refs.tierSelect) refs.tierSelect.value = cam.modelTier;

    const safeUrl = safeMediaUrl(cam.snapshot);
    if (refs.lastSnapshotUrl !== safeUrl) {
      refs.lastSnapshotUrl = safeUrl;
      clear(refs.mediaHost);
      const emptyEl = el('div', { className: 'video-empty' }, 'no snapshot available');
      if (safeUrl) {
        const img = el('img', { src: safeUrl, alt: cam.name, loading: 'lazy' });
        img.addEventListener('error', () => {
          if (img.parentNode === refs.mediaHost) {
            refs.mediaHost.replaceChild(emptyEl, img);
          }
        });
        refs.mediaHost.appendChild(img);
      } else {
        refs.mediaHost.appendChild(emptyEl);
      }
    }

    clear(refs.savedZonesHost);
    const zOverlay = zonePolyOverlayEl(zones);
    if (zOverlay) refs.savedZonesHost.appendChild(zOverlay);

    clear(refs.tracksHost);
    const tOverlay = trackBBoxOverlayEl(activeTracks);
    if (tOverlay) refs.tracksHost.appendChild(tOverlay);

    clear(refs.zoneLegendSlot);
    if (zones.length === 0) {
      refs.zoneLegendSlot.appendChild(el('span', { className: 'mono text-zinc-600', style: { fontSize: '10px' } }, 'no zones configured'));
    } else {
      for (const z of zones) {
        refs.zoneLegendSlot.appendChild(badgeEl(`${z.name} · ${z.type}`, (ZONE_META[z.type] && ZONE_META[z.type].badge) || 'badge--zinc', safeHexColor(z.color)));
      }
    }

    refs.zonesCountLabel.textContent = `${zones.length} zone(s)`;
    clear(refs.zonesListSlot);
    if (zones.length === 0) {
      refs.zonesListSlot.appendChild(el('div', { className: 'text-zinc-600', style: { fontSize: '11px' } }, 'No zones configured on this camera yet.'));
    } else {
      for (const z of zones) {
        refs.zonesListSlot.appendChild(
          el(
            'div',
            {
              className: 'row',
              style: {
                borderRadius: '4px',
                border: '1px solid rgba(39,39,42,0.75)',
                background: 'rgba(9,9,11,0.55)',
                padding: '5px 8px',
              },
            },
            el('span', { className: 'badge-dot', style: { backgroundColor: safeHexColor(z.color) } }),
            el('span', { className: 'flex-1 truncate text-zinc-200', style: { fontSize: '12px' } }, z.name),
            zoneTypeBadge(z.type),
            el('span', { className: 'mono text-zinc-600 hide-sm', style: { fontSize: '9px' } }, `${(z.polygon || []).length} pts`),
            el(
              'button',
              {
                type: 'button',
                className: 'icon-btn icon-btn--danger',
                title: `Delete ${z.name}`,
                'aria-label': `Delete zone ${z.name}`,
                onClick: () =>
                  openConfirmDialog({
                    title: `Delete zone “${z.name}”?`,
                    description: 'Rules referencing this zone will stop matching. This takes effect immediately.',
                    confirmLabel: 'DELETE ZONE',
                    confirmClass: 'btn-red',
                    onConfirm: () =>
                      refs.patchCamera(
                        { zones: zones.filter((item) => item.id !== z.id) },
                        `Zone “${z.name}” deleted`
                      ),
                  }),
              },
              iconSvg('x', 13)
            )
          )
        );
      }
    }

    clear(refs.metaSlot);
    const metaRows = [
      ['streamUrl', cam.streamUrl || '— (redacted)'],
      ['resolution', cam.resolution || '—'],
      ['fps (configured)', String(cam.fps ?? '—')],
      ['orientation', cam.orientation || '—'],
      ['edgeDevice', cam.edgeDevice || '—'],
      ['calibration', JSON.stringify(cam.calibration || {})],
    ];
    for (const [k, v] of metaRows) {
      refs.metaSlot.appendChild(metaCellEl(k, v));
    }

    const tel = normalizeTelemetry(cam.telemetry);
    if (tel) {
      refs.metaSlot.appendChild(
        metaCellEl(
          'worker inference',
          tel.inferenceMs !== null ? el('span', { className: 'text-emerald-300' }, `${tel.inferenceMs.toFixed(1)} ms`) : '—',
          true
        )
      );
      refs.metaSlot.appendChild(
        metaCellEl(
          'worker fps',
          tel.fps !== null ? el('span', { className: 'text-emerald-300' }, `${tel.fps.toFixed(1)} fps`) : '—',
          true
        )
      );
      refs.metaSlot.appendChild(
        metaCellEl(
          'frames dropped',
          tel.framesDropped > 0
            ? badgeEl(`${tel.framesDropped} dropped`, 'badge--amber badge-sm')
            : el('span', { className: 'text-zinc-300' }, '0'),
          false
        )
      );
    }

    clear(refs.recentSlot);
    refs.recentSlot.appendChild(el('div', { className: 'section-label' }, `Recent events · ${cam.id}`));
    if (recentEvents.length === 0) {
      refs.recentSlot.appendChild(el('div', { className: 'empty-state', style: { padding: '14px' } }, el('span', { className: 'text-zinc-600', style: { fontSize: '12px' } }, 'no events for this camera')));
    } else {
      for (const e of recentEvents.slice(0, 5)) {
        refs.recentSlot.appendChild(
          el(
            'button',
            { type: 'button', className: 'high-row', onClick: () => openEventModal(e.id) },
            severityBadge(e.severity),
            el('span', { className: 'flex-1 truncate text-zinc-300', style: { fontSize: '12px' } }, e.summary),
            el('span', { className: 'mono text-zinc-600', style: { fontSize: '10px' } }, timeAgo(e.timestamp))
          )
        );
      }
    }
  }

  // ─── Track Detail Modal ─────────────────────────────────────────────────

  function openTrackModal(trackId) {
    state.activeModal = { type: 'track', id: trackId };
    state.modalData = null;
    state.modalLoading = true;
    state.modalError = null;
    modalLiveRefs = null;
    renderModalShell();
    fetchActiveModalData(false);
  }

  function buildTrackModal() {
    const data = state.modalData;
    const t = data && data.track;
    if (!t) return;

    const headerSlot = el('div');
    const trailSlot = el('div', { className: 'stack-sm' });
    const metaSlot = el('div', { className: 'sub-box meta-grid-3' });
    const relatedSlot = el('div', { className: 'stack-sm' });

    modalLiveRefs = { key: `track:${t.id}`, headerSlot, trailSlot, metaSlot, relatedSlot };
    wrapModalBox('', [el('div', { className: 'stack-md' }, headerSlot, trailSlot, metaSlot, relatedSlot)]);
    refreshTrackModalLive();
  }

  function refreshTrackModalLive() {
    const refs = modalLiveRefs;
    const data = state.modalData;
    if (!refs || !data || !data.track) return;
    const t = data.track;
    const band = confidenceBand(t.confidence);
    const related = Array.isArray(data.relatedEvents) ? data.relatedEvents : [];

    clear(refs.headerSlot);
    refs.headerSlot.appendChild(
      modalHeaderEl(
        [
          iconSvg(objectIconName(t.objectType), 16, 'text-zinc-400'),
          el('span', { className: 'text-zinc-100' }, `${trackPrefix(t.objectType)}#${t.trackNum}`),
          objectChip(t.objectType),
          badgeEl(`${band.label} · ${Math.round((Number(t.confidence) || 0) * 100)}%`, band.badge),
          statusBadge(t.status),
        ],
        [
          el(
            'div',
            null,
            el('span', { className: 'mono' }, t.cameraId),
            t.currentZone ? ` · zone ${t.currentZone}` : ' · outside configured zones',
            ' · confidence band per spec policy'
          ),
        ]
      )
    );

    clear(refs.trailSlot);
    refs.trailSlot.appendChild(el('div', { className: 'section-label' }, 'Movement trail · newest point highlighted'));
    refs.trailSlot.appendChild(trailSvgEl(t.trail || [], { color: objectMeta(t.objectType).hex, tall: true, emptyHint: 'No trail points recorded yet' }));

    const bb = t.bbox || { x: 0, y: 0, w: 0, h: 0 };
    clear(refs.metaSlot);
    refs.metaSlot.append(
      metaCellEl('confidence', Number(t.confidence || 0).toFixed(3)),
      metaCellEl('frames confirmed', String(t.framesConfirmed)),
      metaCellEl('status', t.status),
      metaCellEl('first seen', timeAgo(t.firstSeen)),
      metaCellEl('last seen', timeAgo(t.lastSeen)),
      metaCellEl('bbox (norm)', `${Number(bb.x).toFixed(2)}, ${Number(bb.y).toFixed(2)} · ${Number(bb.w).toFixed(2)}×${Number(bb.h).toFixed(2)}`)
    );

    clear(refs.relatedSlot);
    refs.relatedSlot.appendChild(el('div', { className: 'section-label' }, 'Related events · same camera timeline'));
    if (related.length === 0) {
      refs.relatedSlot.appendChild(el('div', { className: 'empty-state', style: { padding: '14px' } }, el('span', { className: 'text-zinc-600', style: { fontSize: '12px' } }, 'no related events')));
    } else {
      for (const e of related) {
        refs.relatedSlot.appendChild(
          el(
            'button',
            { type: 'button', className: 'high-row', onClick: () => openEventModal(e.id) },
            severityBadge(e.severity),
            el('span', { className: 'flex-1 truncate text-zinc-300', style: { fontSize: '12px' } }, e.summary),
            el('span', { className: 'mono text-zinc-600', style: { fontSize: '10px' } }, timeAgo(e.timestamp))
          )
        );
      }
    }
  }

  // ─── Register Camera Modal (POST /api/cameras) ──────────────────────────

  function openRegisterCameraModal() {
    state.activeModal = { type: 'register-camera' };
    modalLiveRefs = null;

    const idIn = el('input', { type: 'text', className: 'input mono', placeholder: 'CAM-01', required: true });
    const nameIn = el('input', { type: 'text', className: 'input', placeholder: 'Main Entrance', required: true });
    const locIn = el('input', { type: 'text', className: 'input', placeholder: 'North Lobby' });
    const streamIn = el('input', { type: 'url', className: 'input mono', placeholder: 'rtsp://vms.local:8554/cam01_main' });
    const resIn = el('input', { type: 'text', className: 'input mono', value: '1920x1080', placeholder: '1920x1080' });
    const fpsIn = el('input', { type: 'number', className: 'input mono', value: '25', min: '1', max: '120', step: '1' });
    const orientSel = el('select', { className: 'select mono' }, ...ORIENTATIONS.map((o) => el('option', { value: o }, o)));
    const tierSel = el('select', { className: 'select mono' }, ...MODEL_TIERS.map((t) => el('option', { value: t }, t)));
    const edgeIn = el('input', { type: 'text', className: 'input mono', placeholder: 'jetson-orin-01 (optional)' });

    const submitBtn = el('button', { type: 'submit', className: 'btn btn-emerald' }, 'REGISTER CAMERA');

    const form = el(
      'form',
      {
        className: 'stack-md',
        onSubmit: async (ev) => {
          ev.preventDefault();
          const id = idIn.value.trim().toUpperCase();
          const name = nameIn.value.trim();
          const location = locIn.value.trim();
          const streamUrl = streamIn.value.trim();
          const resolution = resIn.value.trim();
          const fps = Number.parseInt(fpsIn.value, 10);
          const edgeDevice = edgeIn.value.trim();

          if (!ID_RE.test(id)) {
            showToast('error', 'Invalid Camera ID', 'Use 1–64 chars matching [A-Za-z0-9._:-], starting with letter or digit.');
            return;
          }
          if (!name) {
            showToast('error', 'Camera name is required');
            return;
          }
          if (streamUrl) {
            try {
              const u = new URL(streamUrl);
              if (!['rtsp:', 'rtsps:', 'http:', 'https:'].includes(u.protocol) || !u.hostname) {
                throw new Error('bad protocol');
              }
            } catch {
              showToast('error', 'Invalid streamUrl', 'Must be a valid rtsp://, rtsps://, http://, or https:// URL.');
              return;
            }
          }
          if (resolution && !RESOLUTION_RE.test(resolution)) {
            showToast('error', 'Invalid resolution', 'Expected format WIDTHxHEIGHT, e.g. 1920x1080.');
            return;
          }
          if (!Number.isInteger(fps) || fps < 1 || fps > 120) {
            showToast('error', 'Invalid FPS', 'FPS must be an integer between 1 and 120.');
            return;
          }

          const payload = {
            id,
            name,
            fps,
            orientation: orientSel.value,
            modelTier: tierSel.value,
          };
          if (location) payload.location = location;
          if (streamUrl) payload.streamUrl = streamUrl;
          if (resolution) payload.resolution = resolution;
          if (edgeDevice) payload.edgeDevice = edgeDevice;

          submitBtn.disabled = true;
          try {
            const res = await apiSend('/api/cameras', 'POST', payload);
            const createdId = (res && res.camera && res.camera.id) || id;
            showToast('success', `Camera ${createdId} registered`, 'Stream URL is stored server-side and redacted from operator reads.');
            closeModal();
            await Promise.all([fetchCameras(), fetchDashboard()]);
          } catch (err) {
            showToast('error', 'Registration failed', err.message);
            submitBtn.disabled = false;
          }
        },
      },
      modalHeaderEl(
        [iconSvg('cctv', 16, 'text-emerald-400'), 'Register Camera'],
        ['Register an RTSP / ONVIF camera feed for live edge worker ingestion. Credentials in streamUrl are redacted on operator reads.']
      ),
      el(
        'div',
        { className: 'form-grid-2' },
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Camera ID *'), idIn),
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Display Name *'), nameIn)
      ),
      el(
        'div',
        { className: 'form-grid-2' },
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Location'), locIn),
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Edge Device'), edgeIn)
      ),
      el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Stream URL (RTSP / RTSPS / HTTP / HTTPS)'), streamIn),
      el(
        'div',
        { className: 'form-grid-2' },
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Resolution'), resIn),
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'FPS (1–120)'), fpsIn)
      ),
      el(
        'div',
        { className: 'form-grid-2' },
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Orientation'), orientSel),
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Model Tier'), tierSel)
      ),
      el(
        'div',
        { className: 'soc-modal-footer' },
        el('button', { type: 'button', className: 'btn btn-ghost', onClick: closeModal }, 'CANCEL'),
        submitBtn
      )
    );

    wrapModalBox('', [form]);
    idIn.focus();
  }

  // ─── Register Model Modal (POST /api/models) ────────────────────────────

  function openRegisterModelModal() {
    state.activeModal = { type: 'register-model' };
    modalLiveRefs = null;

    const idIn = el('input', { type: 'text', className: 'input mono', placeholder: 'yolo26s-weapon-v1.0', required: true });
    const variantSel = el('select', { className: 'select mono' }, ...MODEL_VARIANTS.map((v) => el('option', { value: v }, v)));
    variantSel.value = 'yolo26s';
    const tierSel = el('select', { className: 'select mono' }, ...REGISTRY_TIERS.map((t) => el('option', { value: t }, t)));
    const datasetIn = el('input', { type: 'number', className: 'input mono', min: '0', step: '1', placeholder: 'e.g. 25000 (optional)' });
    const notesIn = el('textarea', { className: 'textarea', placeholder: 'Training corpus, SHA-256 digest notes, deployment target… (optional)' });

    const formatChecks = REGISTRY_FORMATS.map((fmt) => {
      const cb = el('input', { type: 'checkbox', value: fmt, checked: fmt === 'onnx' });
      return { fmt, cb, pill: el('label', { className: 'checkbox-pill' }, cb, fmt.toUpperCase()) };
    });

    const metricInputs = {
      mAP50: el('input', { type: 'number', className: 'input input-sm', step: '0.001', min: '0', max: '1', placeholder: '0.912' }),
      precision: el('input', { type: 'number', className: 'input input-sm', step: '0.001', min: '0', max: '1', placeholder: '0.930' }),
      recall: el('input', { type: 'number', className: 'input input-sm', step: '0.001', min: '0', max: '1', placeholder: '0.885' }),
      latencyMs: el('input', { type: 'number', className: 'input input-sm', step: '0.1', min: '0', placeholder: '14.2' }),
      fps: el('input', { type: 'number', className: 'input input-sm', step: '1', min: '0', placeholder: '70' }),
      falsePositiveRate: el('input', { type: 'number', className: 'input input-sm', step: '0.001', min: '0', max: '1', placeholder: '0.015' }),
      falseNegativeRate: el('input', { type: 'number', className: 'input input-sm', step: '0.001', min: '0', max: '1', placeholder: '0.040' }),
    };

    const submitBtn = el('button', { type: 'submit', className: 'btn btn-emerald' }, 'REGISTER MODEL');

    const form = el(
      'form',
      {
        className: 'stack-md',
        onSubmit: async (ev) => {
          ev.preventDefault();
          const id = idIn.value.trim();
          if (!ID_RE.test(id)) {
            showToast('error', 'Invalid Model ID', 'Use 1–64 chars matching [A-Za-z0-9._:-], starting with letter or digit.');
            return;
          }
          const formats = formatChecks.filter((f) => f.cb.checked).map((f) => f.fmt);
          if (formats.length === 0) {
            showToast('error', 'Select at least one export format');
            return;
          }

          const payload = {
            id,
            variant: variantSel.value,
            tier: tierSel.value,
            formats,
          };

          const dsRaw = datasetIn.value.trim();
          if (dsRaw !== '') {
            const ds = Number.parseInt(dsRaw, 10);
            if (!Number.isInteger(ds) || ds < 0) {
              showToast('error', 'Dataset size must be a non-negative integer');
              return;
            }
            payload.datasetSize = ds;
          }

          const notes = notesIn.value.trim();
          if (notes) payload.notes = notes;

          const metrics = {};
          for (const [k, inp] of Object.entries(metricInputs)) {
            const raw = inp.value.trim();
            if (raw === '') continue;
            const num = Number(raw);
            if (!Number.isFinite(num) || num < 0) {
              showToast('error', `Invalid metric value for ${k}`);
              return;
            }
            metrics[k] = num;
          }
          if (Object.keys(metrics).length > 0) {
            payload.metrics = metrics;
          }

          submitBtn.disabled = true;
          try {
            await apiSend('/api/models', 'POST', payload);
            showToast('success', `Model ${id} registered`, 'Promote in registry to mark active metadata; workers load weights via SOC_MODEL_PATH.');
            closeModal();
            await Promise.all([fetchModels(), fetchDashboard()]);
          } catch (err) {
            showToast('error', 'Registration failed', err.message);
            submitBtn.disabled = false;
          }
        },
      },
      modalHeaderEl(
        [iconSvg('brain', 16, 'text-emerald-400'), 'Register Model Version'],
        ['Record a trained YOLO26 model version for evaluation metrics and alert provenance. Workers load actual ONNX/TensorRT weights locally via SOC_MODEL_PATH.']
      ),
      el(
        'div',
        { className: 'form-grid-2' },
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Model ID *'), idIn),
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Dataset Size (images)'), datasetIn)
      ),
      el(
        'div',
        { className: 'form-grid-2' },
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Variant *'), variantSel),
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Deployment Tier *'), tierSel)
      ),
      el(
        'div',
        { className: 'field' },
        el('label', { className: 'field-label' }, 'Export Formats *'),
        el('div', { className: 'row-wrap' }, ...formatChecks.map((f) => f.pill))
      ),
      el(
        'div',
        { className: 'sub-box stack-sm' },
        el('div', { className: 'section-label' }, 'Optional evaluation metrics'),
        el(
          'div',
          { className: 'form-grid-3' },
          el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'mAP@50 (0..1)'), metricInputs.mAP50),
          el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Precision (0..1)'), metricInputs.precision),
          el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Recall (0..1)'), metricInputs.recall),
          el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Latency (ms)'), metricInputs.latencyMs),
          el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'FPS'), metricInputs.fps),
          el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'FP rate (0..1)'), metricInputs.falsePositiveRate),
          el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'FN rate (0..1)'), metricInputs.falseNegativeRate)
        )
      ),
      el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Notes'), notesIn),
      el(
        'div',
        { className: 'soc-modal-footer' },
        el('button', { type: 'button', className: 'btn btn-ghost', onClick: closeModal }, 'CANCEL'),
        submitBtn
      )
    );

    wrapModalBox('', [form]);
    idIn.focus();
  }

  // ─── Rule Create / Duplicate Modal (POST /api/rules) ────────────────────

  function buildConditionPayload(row) {
    if (row.op === 'exists' || row.op === 'missing') {
      return { field: row.field, op: row.op, value: null };
    }
    if (row.op === 'in') {
      return {
        field: row.field,
        op: row.op,
        value: row.value
          .split(',')
          .map((s) => s.trim())
          .filter(Boolean),
      };
    }
    if (row.field === 'afterHours') {
      return { field: row.field, op: row.op, value: row.value.trim().toLowerCase() === 'true' };
    }
    if (NUMERIC_RULE_FIELDS.has(row.field)) {
      const trimmed = row.value.trim();
      const num = Number(trimmed);
      return { field: row.field, op: row.op, value: trimmed === '' || Number.isNaN(num) ? trimmed : num };
    }
    return { field: row.field, op: row.op, value: row.value.trim() };
  }

  function openRuleFormModal(duplicateFrom) {
    state.activeModal = { type: 'rule-form' };
    modalLiveRefs = null;

    const nameIn = el('input', {
      type: 'text',
      className: 'input mono',
      placeholder: 'weapon_in_restricted_zone',
      value: duplicateFrom ? `${duplicateFrom.name}-copy` : '',
      required: true,
    });
    const descIn = el('textarea', {
      className: 'textarea',
      placeholder: 'What does this rule catch and why…',
      value: duplicateFrom ? duplicateFrom.description || '' : '',
    });
    const sevSel = el('select', { className: 'select mono' }, ...['info', 'suspicious', 'high', 'critical'].map((s) => el('option', { value: s }, s)));
    sevSel.value = duplicateFrom ? duplicateFrom.severity : 'suspicious';

    const actSel = el('select', { className: 'select mono' }, ...RULE_ACTIONS.map((a) => el('option', { value: a }, a)));
    actSel.value = duplicateFrom ? duplicateFrom.action : 'raise_alert';

    const prioSel = el(
      'select',
      { className: 'select mono' },
      el('option', { value: '1' }, '1 · low'),
      el('option', { value: '2' }, '2 · elevated'),
      el('option', { value: '3' }, '3 · top')
    );
    prioSel.value = String(duplicateFrom ? duplicateFrom.priority : 1);

    let rows = duplicateFrom
      ? (duplicateFrom.conditions || []).map((c) => ({
          field: c.field,
          op: c.op,
          value: Array.isArray(c.value) ? c.value.join(', ') : c.value === null || c.value === undefined ? '' : String(c.value),
        }))
      : [{ field: 'objectType', op: 'in', value: 'firearm, knife' }];
    if (rows.length === 0) rows = [{ field: 'objectType', op: 'in', value: 'firearm, knife' }];

    const rowsWrap = el('div', { className: 'stack-sm' });

    function renderCondRows() {
      clear(rowsWrap);
      rows.forEach((row, idx) => {
        const fSel = el(
          'select',
          {
            className: 'select select-sm',
            style: { width: '154px' },
            onChange: (ev) => {
              row.field = ev.target.value;
            },
          },
          ...RULE_FIELDS.map((f) => el('option', { value: f }, f))
        );
        fSel.value = row.field;

        const oSel = el(
          'select',
          {
            className: 'select select-sm',
            style: { width: '88px' },
            onChange: (ev) => {
              row.op = ev.target.value;
              renderCondRows();
            },
          },
          ...RULE_OPS.map((o) => el('option', { value: o }, o))
        );
        oSel.value = row.op;

        const fieldHint =
          row.op === 'in'
            ? 'firearm, knife'
            : row.field === 'afterHours'
              ? 'true | false'
              : row.field === 'zoneType'
                ? 'restricted | flow | public'
                : row.field === 'confidence'
                  ? '0.65'
                  : row.field === 'framesConfirmed'
                    ? '4'
                    : 'value';

        const valIn =
          row.op === 'exists' || row.op === 'missing'
            ? null
            : el('input', {
                type: 'text',
                className: 'input input-sm flex-1',
                style: { minWidth: '120px' },
                value: row.value,
                placeholder: fieldHint,
                onInput: (ev) => {
                  row.value = ev.target.value;
                },
              });

        rowsWrap.appendChild(
          el(
            'div',
            { className: 'row-wrap', style: { gap: '6px' } },
            idx > 0 ? el('span', { className: 'mono text-zinc-600', style: { fontSize: '9px', fontWeight: '700', letterSpacing: '0.14em' } }, 'AND') : null,
            fSel,
            oSel,
            valIn,
            el(
              'button',
              {
                type: 'button',
                className: 'icon-btn icon-btn--danger',
                disabled: rows.length === 1,
                'aria-label': 'Remove condition',
                onClick: () => {
                  if (rows.length <= 1) return;
                  rows = rows.filter((_, i) => i !== idx);
                  renderCondRows();
                },
              },
              iconSvg('x', 14)
            )
          )
        );
      });
    }

    renderCondRows();

    const submitBtn = el('button', { type: 'submit', className: 'btn btn-emerald' }, 'CREATE RULE');

    const form = el(
      'form',
      {
        className: 'stack-md',
        onSubmit: async (ev) => {
          ev.preventDefault();
          const name = nameIn.value.trim();
          if (!name) {
            showToast('error', 'Rule name is required');
            return;
          }
          if (rows.length === 0) {
            showToast('error', 'At least one condition is required');
            return;
          }
          const conditions = rows.map(buildConditionPayload);
          for (const c of conditions) {
            if (c.op === 'in' && (!Array.isArray(c.value) || c.value.length === 0)) {
              showToast('error', `Condition on ${c.field} requires at least one comma-separated value`);
              return;
            }
            if (c.op !== 'exists' && c.op !== 'missing' && c.op !== 'in' && c.value === '') {
              showToast('error', `Condition on ${c.field} requires a value`);
              return;
            }
          }

          submitBtn.disabled = true;
          try {
            await apiSend('/api/rules', 'POST', {
              name,
              description: descIn.value.trim(),
              severity: sevSel.value,
              action: actSel.value,
              priority: Number.parseInt(prioSel.value, 10),
              enabled: true,
              conditions,
            });
            showToast('success', `Rule “${name}” created`, 'Active immediately on the live event engine.');
            closeModal();
            await fetchRules();
          } catch (err) {
            showToast('error', 'Create rule failed', err.message);
            submitBtn.disabled = false;
          }
        },
      },
      modalHeaderEl(
        [iconSvg('rules', 16, 'text-emerald-400'), duplicateFrom ? 'Duplicate event-engine rule' : 'New event-engine rule'],
        ['Conditions are ANDed. Rules are evaluated against temporally verified tracks — never single-frame detections.']
      ),
      el(
        'div',
        { className: 'form-grid-2' },
        el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Name *'), nameIn),
        el(
          'div',
          { className: 'form-grid-3' },
          el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Severity'), sevSel),
          el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Action'), actSel),
          el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Priority'), prioSel)
        )
      ),
      el('div', { className: 'field' }, el('label', { className: 'field-label' }, 'Description'), descIn),
      el(
        'div',
        { className: 'sub-box stack-sm' },
        el(
          'div',
          { className: 'row-between' },
          el('div', { className: 'section-label' }, 'IF conditions (AND)'),
          el(
            'button',
            {
              type: 'button',
              className: 'btn btn-ghost btn-xs',
              onClick: () => {
                rows.push({ field: 'confidence', op: '>=', value: '0.65' });
                renderCondRows();
              },
            },
            iconSvg('plus', 12),
            'condition'
          )
        ),
        rowsWrap
      ),
      el(
        'div',
        { className: 'soc-modal-footer' },
        el('button', { type: 'button', className: 'btn btn-ghost', onClick: closeModal }, 'CANCEL'),
        submitBtn
      )
    );

    wrapModalBox('', [form]);
    nameIn.focus();
  }

  // ─── Keyboard Shortcuts Help Modal ──────────────────────────────────────

  function openShortcutsModal() {
    state.activeModal = { type: 'shortcuts' };
    modalLiveRefs = null;

    const shortcuts = [
      { keys: ['1', '–', '8'], desc: 'Switch console tabs (Dashboard, Cameras, Events, Tracks, Rules, Models, Architecture, Audit & Ops)' },
      { keys: ['/'], desc: 'Focus Events search input (switches to Events tab if needed)' },
      { keys: ['?'], desc: 'Toggle this keyboard shortcuts reference' },
      { keys: ['Esc'], desc: 'Close any open modal or confirmation dialog' },
    ];

    wrapModalBox('soc-modal--sm', [
      modalHeaderEl(
        [iconSvg('keyboard', 16, 'text-emerald-400'), 'Keyboard Shortcuts'],
        ['Active whenever focus is outside text inputs, textareas, and dropdown selects.']
      ),
      el(
        'div',
        { className: 'shortcuts-list' },
        ...shortcuts.map((s) =>
          el(
            'div',
            { className: 'shortcut-row' },
            el('span', { className: 'text-zinc-300', style: { fontSize: '12px' } }, s.desc),
            el(
              'span',
              { className: 'row', style: { gap: '4px', flexShrink: '0' } },
              ...s.keys.map((k) => (k === '–' ? el('span', { className: 'mono text-zinc-500' }, '–') : el('kbd', { className: 'kbd-key' }, k)))
            )
          )
        )
      ),
      el(
        'div',
        { className: 'soc-modal-footer' },
        el('button', { type: 'button', className: 'btn btn-ghost', onClick: closeModal }, 'CLOSE')
      ),
    ]);
  }

  function isTypingTarget(target) {
    if (!target || typeof target !== 'object') return false;
    const tag = String(target.tagName || '').toUpperCase();
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true;
    if (target.isContentEditable) return true;
    return false;
  }

  // ─── Event Wiring & Adaptive SSE / Polling Loop ─────────────────────────

  for (const btn of tabButtons) {
    btn.addEventListener('click', () => {
      const tab = btn.dataset.tab;
      if (tab) setActiveTab(tab);
    });
  }

  if (audioAlertBtn) {
    audioAlertBtn.addEventListener('click', toggleAudioAlerts);
  }

  if (shortcutsHelpBtn) {
    shortcutsHelpBtn.addEventListener('click', () => {
      if (state.activeModal && state.activeModal.type === 'shortcuts') {
        closeModal();
      } else {
        openShortcutsModal();
      }
    });
  }

  if (alarmBellBtn) {
    alarmBellBtn.addEventListener('click', jumpToCriticalEvents);
  }

  if (modalRoot) {
    modalRoot.addEventListener('click', (ev) => {
      if (ev.target === modalRoot) closeModal();
    });
  }

  if (confirmRoot) {
    confirmRoot.addEventListener('click', (ev) => {
      if (ev.target === confirmRoot) closeConfirmDialog();
    });
  }

  document.addEventListener('keydown', (ev) => {
    if (ev.key === 'Escape') {
      if (state.confirmOpen) {
        closeConfirmDialog();
      } else if (state.activeModal) {
        closeModal();
      }
      return;
    }

    if (ev.ctrlKey || ev.metaKey || ev.altKey) return;
    if (isTypingTarget(ev.target)) return;
    if (state.confirmOpen) return;

    if (ev.key === '?') {
      ev.preventDefault();
      if (state.activeModal && state.activeModal.type === 'shortcuts') {
        closeModal();
      } else {
        openShortcutsModal();
      }
      return;
    }

    if (state.activeModal) return;

    if (ev.key === '/') {
      ev.preventDefault();
      if (state.activeTab !== 'events') {
        setActiveTab('events');
      }
      if (eventsRefs && eventsRefs.searchInput) {
        eventsRefs.searchInput.focus();
        if (typeof eventsRefs.searchInput.select === 'function') {
          eventsRefs.searchInput.select();
        }
      }
      return;
    }

    if (ev.key >= '1' && ev.key <= '8') {
      const idx = Number.parseInt(ev.key, 10) - 1;
      const targetTab = TAB_SHORTCUT_ORDER[idx];
      if (targetTab) {
        ev.preventDefault();
        setActiveTab(targetTab);
      }
    }
  });

  function startPolling() {
    let lastFastAt = Date.now();
    let lastCamerasAt = Date.now();
    let lastSlowAt = Date.now();

    window.setInterval(() => {
      if (document.hidden) return;
      const now = Date.now();
      const sseHealthy = state.sse.status === 'connected';
      const fastInterval = sseHealthy ? POLL_SSE_RECONCILE_MS : POLL_FAST_MS;
      const camerasInterval = sseHealthy ? POLL_SSE_RECONCILE_MS : POLL_CAMERAS_MS;
      const slowInterval = POLL_SLOW_MS;

      const jitterMargin = 150;

      if (now - lastFastAt >= fastInterval - jitterMargin) {
        lastFastAt = now;
        fetchDashboard();
        if (state.activeTab === 'events') fetchEvents(false);
        else if (state.activeTab === 'tracks') fetchTracks(false);
        if (state.activeModal && ['event', 'camera', 'track'].includes(state.activeModal.type)) {
          fetchActiveModalData(true);
        }
      }

      if (now - lastCamerasAt >= camerasInterval - jitterMargin) {
        lastCamerasAt = now;
        if (state.activeTab === 'cameras') fetchCameras();
      }

      if (now - lastSlowAt >= slowInterval - jitterMargin) {
        lastSlowAt = now;
        if (state.activeTab === 'rules') fetchRules();
        else if (state.activeTab === 'models') fetchModels();
        else if (state.activeTab === 'ops') {
          fetchWebhooks();
          fetchAuditLogs(false);
        }
      }
    }, POLL_FAST_MS);

    document.addEventListener('visibilitychange', () => {
      if (document.hidden) return;
      if (state.sse.status !== 'connected') {
        connectSse();
      }
      fetchDashboard();
      if (state.activeTab === 'cameras') fetchCameras();
      else if (state.activeTab === 'events') fetchEvents(false);
      else if (state.activeTab === 'tracks') fetchTracks(false);
      else if (state.activeTab === 'rules') fetchRules();
      else if (state.activeTab === 'models') fetchModels();
      else if (state.activeTab === 'ops') {
        fetchWebhooks();
        fetchAuditLogs(false);
      }
    });
  }

  // Boot
  updateClock();
  window.setInterval(updateClock, 1000);
  updateShellChrome();
  renderCurrentTab();
  fetchDashboard();
  connectSse();
  startPolling();
})();
