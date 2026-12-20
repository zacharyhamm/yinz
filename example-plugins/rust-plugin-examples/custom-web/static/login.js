document.querySelector('form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const status = document.querySelector('#status');
  try {
    const reply = await fetch('/api/login', {method:'POST', headers:{'Content-Type':'application/json'},
      body:JSON.stringify({password:document.querySelector('input').value,label:'Browser smoke'})});
    status.textContent = reply.ok ? 'Logged in' : 'Login failed';
  } catch (_) { status.textContent = 'Login failed'; }
});
