// Fixture section module: the documented mount(element, ctx) contract.
function button(doc, id, label, onClick) {
  const node = doc.createElement('button');
  node.type = 'button';
  node.className = 'button';
  node.id = id;
  node.textContent = label;
  node.addEventListener('click', onClick);
  return node;
}

function text(doc, tag, id) {
  const node = doc.createElement(tag);
  node.id = id;
  return node;
}

export function mount(element, ctx) {
  if (ctx.route.path === 'throw') throw new Error('fixture mount failure');
  const doc = element.ownerDocument;
  const root = doc.createElement('section');
  root.className = 'fixture-section';
  const heading = text(doc, 'h2', 'fixture-heading');
  heading.textContent = `${ctx.section.label} (${ctx.section.id})`;
  const path = text(doc, 'p', 'fixture-path');
  const segments = text(doc, 'p', 'fixture-segments');
  const status = text(doc, 'p', 'fixture-status');
  const mounts = text(doc, 'p', 'fixture-mounts');
  const show = (route) => {
    path.textContent = route.path;
    segments.textContent = JSON.stringify(route.path ? route.path.split('/').map(decodeURIComponent) : []);
  };
  async function loadStatus() {
    status.textContent = 'Loading status…';
    const reply = await ctx.api.get('/api/fixture-section/status');
    if (ctx.signal.aborted) return;
    status.textContent = reply.ok ? `Signed in as ${reply.data.label}` : `Status failed: ${reply.status}`;
  }
  async function openFirstTimeline() {
    const reply = await ctx.api.get('/api/agents');
    const agent = reply.ok ? reply.data.agents.find((row) => row && row.run && row.current_session !== false) : null;
    if (!agent) {
      ctx.toast('No agent with a Timeline');
      return;
    }
    ctx.openTimeline({ id: agent.id, run: agent.run });
  }
  root.append(
    button(doc, 'fixture-runs', 'Run 42', () => ctx.navigate('runs/42')),
    heading, path, segments, status, mounts,
    button(doc, 'fixture-encoded', 'Encoded', () => ctx.navigate(encodeURIComponent('café ü'))),
    button(doc, 'fixture-replace', 'Replace', () => ctx.navigate('replaced', { replace: true })),
    button(doc, 'fixture-refresh', 'Refresh status', loadStatus),
    button(doc, 'fixture-timeline', 'Open Timeline', openFirstTimeline),
    button(doc, 'fixture-agents', 'Agents', () => ctx.openAgents()),
    button(doc, 'fixture-throw', 'Throw', () => ctx.navigate('throw')),
  );
  element.append(root);
  const count = Number(doc.body.dataset.fixtureMounts || 0) + 1;
  doc.body.dataset.fixtureMounts = String(count);
  mounts.textContent = `Mounted ${count}`;
  show(ctx.route);
  loadStatus();
  return {
    update(route) {
      if (route.path === 'throw') throw new Error('fixture update failure');
      show(route);
    },
    unmount() {
      root.remove();
    },
  };
}
