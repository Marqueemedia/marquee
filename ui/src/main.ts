import '@fontsource-variable/geist';
import '@fontsource-variable/geist-mono';
import './styles/main.css';

import { createPinia } from 'pinia';
import { createApp } from 'vue';
import App from './App.vue';
import { i18n } from './i18n';
import { initAppearance } from './lib/themes';
import router from './router';
import { useAppearanceStore } from './stores/appearance';

initAppearance();

const app = createApp(App);
const pinia = createPinia();

app.use(pinia);
app.use(i18n);
app.use(router);

useAppearanceStore(pinia);

app.mount('#app');
