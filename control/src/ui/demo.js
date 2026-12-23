// Made-up services for `kubectl hitari ui --demo`. It behaves like the control service, with
// everything in memory.
{
  const minute = 60_000, user = 'ana', now = () => Date.now();
  const iso = ms => new Date(ms).toISOString();
  const LEVELS = ['off', 'error', 'warn', 'info', 'debug', 'trace'], PER_SECOND = { off: 0, error: 0, warn: 0, info: 0, debug: 9, trace: 40 };
  const UNITS = { s: 1000, m: minute, h: 60 * minute, d: 1440 * minute };
  const long = text => [...text.matchAll(/(\d+)\s*([smhd])/g)].reduce((sum, [, n, unit]) => sum + n * UNITS[unit], 0);
  const rules = more => ({ services: [], minLevel: 'off', maxLevel: 'trace', except: [], duration: { default: '30m', max: '8h' }, maxActiveEach: 5,
    ...more });
  const service = (name, instances, usual = 'info') => ({ name, instances, usual });
  const spaces = {
    shop: {
      policies: [{ name: 'default', spec: rules(), services: [service('basket', 3), service('search', 6, 'info,search::index=warn'), service('shop', 4), service('stock', 2)] }],
      overrides: [],
    },
    payments: {
      policies: [{ name: 'default', services: [service('cards', 3), service('ledger', 2)],
        spec: rules({ minLevel: 'warn', maxLevel: 'debug', except: ['cards::vault'], duration: { default: '15m', max: '1h' } }) }],
      overrides: [],
    },
  };
  let made = 0;
  const add = (space, spec, status, ago = 0) => {
    const name = `${spec.service}-${(0x5a3c + 7919 * ++made).toString(36)}`;
    const change = { name, created: iso(now() - ago), spec: { policyRef: { name: 'default' }, level: 'debug', ...spec }, status };
    spaces[space].overrides.push(change);
    return change;
  };
  const activate = (change, ago = 0) => {
    change.status = { phase: 'Active', message: 'tells the service', expiresAt: iso(now() - ago + long(change.spec.duration ?? '30m')) };
    change.since = now() - ago;
  };
  activate(add('shop', { service: 'shop', level: 'shop::prices=debug', when: 'customer.id == "42"', duration: '20m', requestedBy: 'ana', reason: 'Customer 42 sees wrong prices' }, {}, 7 * minute), 7 * minute);
  activate(add('shop', { service: 'stock', level: 'stock::query=trace', duration: '1h', requestedBy: 'oncall-agent', reason: 'Slow answers since the deploy' }, {}, 22 * minute), 22 * minute);
  activate(add('shop', { service: 'search', level: 'search::index=error', when: '!has(customer.id) || region in ["eu", "uk"]', duration: '4h', requestedBy: 'ben', reason: 'Too noisy during the import' }, {}, 5 * minute), 5 * minute);
  add('shop', { service: 'basket', duration: '30m', requestedBy: 'ben' },
    { phase: 'Ended', message: 'its time is over', endedAt: iso(now() - 50 * minute), added: 18240, instances: 3, confirmed: 3 }, 80 * minute);
  add('shop', { service: 'serach', duration: '30m', requestedBy: 'ana', reason: 'Empty results for "tyre"' },
    { phase: 'Ended', message: 'its time is over', endedAt: iso(now() - 95 * minute), added: 0, instances: 0, confirmed: 0 }, 125 * minute);
  activate(add('payments', { service: 'ledger', level: 'ledger::totals=debug', duration: '15m', requestedBy: 'ben', reason: 'Totals differ by one cent' }, {}, 3 * minute), 3 * minute);

  const parts = spec => spec.level.split(',').map(part => ({ target: part.split('=').at(-2) ?? '', level: part.split('=').at(-1) }));
  const step = space => {
    const { policies, overrides } = spaces[space];
    for (const change of overrides) {
      const { spec, status } = change;
      if (status.phase !== 'Active') continue;
      if (now() >= Date.parse(status.expiresAt)) {
        Object.assign(status, { phase: 'Ended', message: 'its time is over', endedAt: status.expiresAt });
        continue;
      }
      const age = now() - change.since;
      const running = policies[0].services.find(({ name }) => name === spec.service);
      if (age < 1000) continue;
      if (!running) {
        const others = policies[0].services.map(({ name }) => name).join(', ');
        Object.assign(status, { instances: 0, confirmed: 0, message: `no instance of ${spec.service} asks for levels in this namespace, only ${others}` });
        continue;
      }
      // Each instance asks every 5 seconds.
      const confirmed = Math.min(running.instances, Math.floor(age / 5000 * running.instances));
      const share = (spec.level.includes('=') ? 0.3 : 1) * (spec.when ? 0.1 : 1);
      const added = Math.floor(Math.max(0, age - 5000) / 1000 * Math.max(...parts(spec).map(({ level }) => PER_SECOND[level])) * running.instances * share);
      // Usual records come at a steady rate, and only a lower level holds them back.
      const isLower = parts(spec).every(({ level }) => LEVELS.indexOf(level) < LEVELS.indexOf('info'));
      const removed = isLower ? Math.floor(Math.max(0, age - 5000) / 1000 * 3 * running.instances * share) : 0;
      Object.assign(status, { instances: running.instances, confirmed, added, removed, message: `in force on ${confirmed} of ${running.instances} instances` });
    }
  };
  const find = (space, name) => {
    const change = spaces[space].overrides.find(change => change.name === name);
    if (!change) throw new Error(`telemetryoverrides.hitari.dev "${name}" not found`);
    return change;
  };
  self.hitariDemo = {
    me: async () => ({ user, context: 'demo', cluster: ['--context', 'demo'], namespace: 'shop', namespaces: Object.keys(spaces), note: 'A demo with made-up services. You are ana.' }),
    state: async space => {
      step(space);
      return structuredClone(spaces[space]);
    },
    set: async (space, spec) => {
      const change = add(space, spec, {});
      const { except, minLevel, maxLevel } = spaces[space].policies[0].spec;
      if (parts(spec).some(({ target, level }) => LEVELS.indexOf(level) > LEVELS.indexOf(maxLevel) || LEVELS.indexOf(level) < LEVELS.indexOf(minLevel) || except.some(start => target.startsWith(start)))) {
        change.status = { phase: 'Denied', message: 'the policy does not allow it', endedAt: iso(now()) };
      } else activate(change);
    },
    // Only the real one can read CEL.
    check: async () => ({}),
    end: async (space, name) => {
      const change = find(space, name);
      spaces[space].overrides = spaces[space].overrides.filter(other => other !== change);
    },
  };
}
