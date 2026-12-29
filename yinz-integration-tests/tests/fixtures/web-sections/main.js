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
  // At 'long' the rows appear only after the status reply, like a run list.
  const rows = text(doc, 'ol', 'fixture-rows');
  let loaded = false;
  const showRows = () => {
    // Issues fill the document synchronously, including on a cached module visit.
    const count = ctx.route.path.startsWith('issues/') || (loaded && ctx.route.path === 'long') ? 80 : 0;
    if (rows.children.length === count) return;
    rows.replaceChildren(...Array.from({ length: count }, (_, i) => {
      const item = doc.createElement('li');
      item.textContent = `Fixture row ${i + 1}`;
      return item;
    }));
  };
  const show = (route) => {
    path.textContent = route.path;
    segments.textContent = JSON.stringify(route.path ? route.path.split('/').map(decodeURIComponent) : []);
    showRows();
  };
  async function loadStatus() {
    status.textContent = 'Loading status…';
    const reply = await ctx.api.get(`/api/plugins/${ctx.section.id}/status`);
    if (ctx.signal.aborted) return;
    status.textContent = reply.ok ? `Signed in as ${reply.data.label}` : `Status failed: ${reply.status}`;
    loaded = true;
    showRows();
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
    rows,
  );
  // Keep the asynchronous status below the synchronous discussion so a wrapped
  // status cannot shift the rows after the browser restores a history entry.
  if (ctx.route.path.startsWith('issues/')) root.append(status);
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

// The Inspector receives a fresh mount for every verified selection.
export async function mountInspector(element, ctx) {
  const { agent, card, run } = ctx.inspector;
  const doc = element.ownerDocument;
  const reply = await ctx.api.get(`/api/plugins/${ctx.section.id}/${ctx.route.path}`);
  if (ctx.signal.aborted) return;
  if (!reply.ok) throw new Error('fixture discussion failed');
  const heading = text(doc, 'h2', 'fixture-discussion');
  heading.textContent = reply.data.description;
  const identity = text(doc, 'p', 'fixture-agent');
  identity.textContent = JSON.stringify({ agent, card, run });
  const comments = text(doc, 'ol', 'fixture-comments');
  for (const comment of reply.data.comments) {
    const line = doc.createElement('li');
    line.textContent = comment;
    comments.append(line);
  }
  element.append(heading, identity, comments, button(doc, 'fixture-full', 'Open section', () => ctx.navigate(ctx.route.path)));
  return () => {
    element.replaceChildren();
    doc.body.dataset.inspectorClosed = String(Number(doc.body.dataset.inspectorClosed || 0) + 1);
  };
}
