/** What of the stored logs and traces a condition is about, by the rules of the services. */

type Attributes = Record<string, string[]>;

/** What `preview/src/lib.rs` reads. */
export interface Stored {
  target?: string;
  level?: string;
  attributes: Attributes;
  own?: Attributes;
  isComplete: boolean;
}

/** A stored log record or span, as shown to a person. */
export interface Item extends Stored {
  title: string;
  /** In milliseconds. */
  time: number;
  traceId?: string;
  spanId?: string;
}

export type Verdict = 'other' | 'fails' | 'holds' | 'heldBack' | 'inside' | 'unknown';

interface Answer {
  /** Attributes that nothing stored has, with the name that they do have, if any. */
  missing: Record<string, string | null>;
  verdicts: Verdict[];
}

interface Exports {
  memory: WebAssembly.Memory;
  room: (length: number) => number;
  judge: (at: number, length: number) => number;
}

export type Judge = (question: { when: string; levels: string; records: Stored[] }) => Answer;

/** Throws what is wrong with the condition or the levels. */
export const judgeOf = async (wasm: BufferSource): Promise<Judge> => {
  const { instance } = await WebAssembly.instantiate(wasm);
  const { memory, room, judge } = instance.exports as unknown as Exports;
  return (question) => {
    const text = new TextEncoder().encode(JSON.stringify(question));
    const at = room(text.length);
    new Uint8Array(memory.buffer, at, text.length).set(text);
    const answered = judge(at, text.length);
    const length = new DataView(memory.buffer).getUint32(answered, true);
    const answer = JSON.parse(new TextDecoder().decode(new Uint8Array(memory.buffer, answered + 4, length)));
    if (answer.Err !== undefined) {
      throw new Error(answer.Err);
    }
    return answer.Ok;
  };
};

interface KeyValue {
  key: string;
  value?: Record<string, unknown>;
}

/** A trace in the JSON of OTLP, as Tempo gives it. */
export interface Trace {
  batches?: Array<{
    resource?: { attributes?: KeyValue[] };
    scopeSpans?: Array<{
      spans?: Array<{
        spanId: string;
        parentSpanId?: string;
        name: string;
        kind?: string;
        startTimeUnixNano: string;
        attributes?: KeyValue[];
      }>;
    }>;
  }>;
}

export interface Line {
  /** In nanoseconds. */
  time: string;
  text: string;
  labels: Record<string, string>;
}

const attributesOf = (all: KeyValue[] = []): Attributes =>
  Object.fromEntries(all.map(({ key, value = {} }) => [key, [String(Object.values(value)[0])]]));

const join = (all: Attributes[]) => {
  const joined: Attributes = {};
  for (const [name, values] of all.flatMap(Object.entries<string[]>)) {
    joined[name] = [...new Set([...(joined[name] ?? []), ...values])];
  }
  return joined;
};

/** Tempo writes an id in base64, and Loki in hexadecimal digits. */
const idOf = (base64 = '') => [...atob(base64)].map((c) => c.charCodeAt(0).toString(16).padStart(2, '0')).join('');

const millis = (nanos: string) => Number(nanos) / 1e6;

interface Span extends Item {
  parent: string;
  isEntry: boolean;
}

/** The spans of a service, by their ids. Those of others are not around a record in it. */
const spansOf = (service: string, traceId: string, { batches = [] }: Trace) => {
  const spans = new Map<string, Span>();
  for (const { resource, scopeSpans = [] } of batches) {
    if (attributesOf(resource?.attributes)['service.name']?.[0] !== service) {
      continue;
    }
    for (const span of scopeSpans.flatMap(({ spans = [] }) => spans)) {
      const own = attributesOf(span.attributes);
      const first = (...names: string[]) => names.map((name) => own[name]?.[0]).find(Boolean);
      const spanId = idOf(span.spanId);
      spans.set(spanId, {
        spanId,
        traceId,
        title: span.name,
        time: millis(span.startTimeUnixNano),
        target: first('target', 'code.module.name', 'code.namespace'),
        level: first('level'),
        own,
        parent: idOf(span.parentSpanId),
        // Something else called the service here.
        isEntry: !span.parentSpanId || /SERVER|CONSUMER/.test(span.kind ?? ''),
        attributes: {},
        isComplete: false,
      });
    }
  }
  const around = (id: string): Pick<Stored, 'attributes' | 'isComplete'> => {
    const found = [];
    const seen = new Set<string>();
    for (let at = spans.get(id); at && !seen.has(at.spanId!); at = spans.get(at.parent)) {
      found.push(at.own!);
      seen.add(at.spanId!);
      if (at.isEntry) {
        return { attributes: join(found), isComplete: true };
      }
    }
    return { attributes: join(found), isComplete: false };
  };
  for (const span of spans.values()) {
    Object.assign(span, span.isEntry ? { isComplete: true } : around(span.parent));
  }
  return { spans, around };
};

// What Loki and the exporters add to a record. A service doesn't know it by these names.
const ADDED =
  /^(detected_level|flags|level|severity_(number|text)|observed_timestamp|(trace|span)_?id|scope_name|service_name|(host|os|container|k8s|telemetry_sdk)_\w+)$/i;

/** Turns what Loki and Tempo have into what the service knew. The traces go by their ids. */
export const itemsOf = (service: string, lines: Line[], traces: Map<string, Trace | undefined>) => {
  const known = new Map(
    [...traces].flatMap(([id, trace]) => (trace ? [[id, spansOf(service, id, trace)] as const] : []))
  );
  const logs = lines.flatMap(({ time, text, labels }): Item[] => {
    const traceId = labels.trace_id;
    if (traceId && !traces.has(traceId)) {
      return [];
    }
    const own = Object.entries(labels).filter(([name]) => !ADDED.test(name));
    const mine: Attributes = { ...Object.fromEntries(own.map(([name, value]) => [name, [value]])), message: [text] };
    const { attributes, isComplete } = (traceId ? known.get(traceId)?.around(labels.span_id) : undefined) ?? {
      attributes: {},
      isComplete: !traceId,
    };
    return [
      {
        title: text,
        time: millis(time),
        traceId,
        spanId: labels.span_id,
        target: labels.target ?? labels.scope_name ?? labels.code_module_name ?? labels.code_namespace,
        level: labels.level ?? labels.severity_text ?? labels.detected_level,
        attributes: join([mine, attributes]),
        isComplete,
      },
    ];
  });
  return { logs, traces: [...known.values()].flatMap(({ spans }) => [...spans.values()] as Item[]) };
};

export interface Result {
  all: number;
  counts: Record<Verdict, number>;
  /** Of those that match, or else of those that only what is inside of matches. */
  examples: Item[];
  missing: Answer['missing'];
}

export const resultOf = (judge: Judge, items: Item[], levels: string, when: string): Result => {
  const records = items.map(({ target, level, attributes, own, isComplete }) => ({ target, level, attributes, own, isComplete }));
  const { missing, verdicts } = judge({ when, levels, records });
  const counts: Result['counts'] = { other: 0, fails: 0, holds: 0, heldBack: 0, inside: 0, unknown: 0 };
  verdicts.forEach((verdict) => counts[verdict]++);
  const of = (...wanted: Verdict[]) => items.filter((_, i) => wanted.includes(verdicts[i]));
  const matches = of('holds', 'heldBack');
  const examples = (matches.length ? matches : of('inside')).sort((a, b) => b.time - a.time);
  return { all: items.length, counts, examples: examples.slice(0, 3), missing };
};
