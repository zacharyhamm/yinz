document.querySelector('form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const status = document.querySelector('#status');
  const input = document.querySelector('#password');
  const body = JSON.stringify({password: input.value, label: 'Browser smoke'});
  input.value = '';
  status.textContent = 'Logging in…';
  try {
    const reply = await fetch('/api/login', {
      method: 'POST', headers: {'Content-Type': 'application/json'}, body
    });
    if (!reply.ok) throw new Error();
    const {token} = await reply.json();
    if (typeof token !== 'string' || !token) throw new Error();
    const echo = await fetch('/api/echo/7', {headers: {Authorization: `Bearer ${token}`}});
    if (!echo.ok || await echo.text() !== 'GET:7') throw new Error();
    status.textContent = 'Logged in';
  } catch {
    status.textContent = 'Login failed. Try again.';
  }
});
