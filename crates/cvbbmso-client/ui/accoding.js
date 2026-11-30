const { invoke } = window.__TAURI__.core;
const status = document.querySelector('[role="status"]');

for (const button of document.querySelectorAll('[data-navigation]')) {
  button.addEventListener('click', async () => {
    button.disabled = true;
    status.textContent = '';
    try {
      await invoke('navigate_accoding', { action: button.dataset.navigation });
    } catch (error) {
      status.textContent = typeof error === 'string' ? error : '无法操作 Accoding 页面。';
    } finally {
      button.disabled = false;
    }
  });
  button.disabled = false;
}
