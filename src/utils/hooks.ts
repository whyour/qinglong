import { useState, useEffect, useSyncExternalStore } from 'react';

export const useCtx = () => {
  // Match ProLayout's xs/sm breakpoint, including narrow desktop windows.
  const [isPhone, setIsPhone] = useState(
    () =>
      typeof window !== 'undefined' &&
      window.matchMedia('(max-width: 767.99px)').matches,
  );

  useEffect(() => {
    const media = window.matchMedia('(max-width: 767.99px)');
    const update = () => {
      setIsPhone(media.matches);
      document.body.setAttribute(
        'data-mode',
        media.matches ? 'phone' : 'desktop',
      );
    };
    update();
    if (typeof media.addEventListener === 'function') {
      media.addEventListener('change', update);
      return () => media.removeEventListener('change', update);
    }
    media.addListener(update);
    return () => media.removeListener(update);
  }, []);

  return {
    headerStyle: {
      padding: '4px 16px 4px 15px',
      position: 'sticky',
      top: 0,
      left: 0,
      zIndex: 20,
      marginTop: 0,
      width: isPhone ? 'auto' : '100%',
      marginLeft: 0,
    } as any,
    isPhone,
  };
};

const themeChangeEvent = 'qinglong-theme-change';

function currentTheme() {
  const preference = localStorage.getItem('qinglong_dark_theme');
  const dark =
    preference === 'dark' ||
    (preference !== 'light' &&
      window.matchMedia('(prefers-color-scheme: dark)').matches);
  return dark ? 'vs-dark' : 'vs';
}

function subscribeTheme(update: () => void) {
  const media = window.matchMedia('(prefers-color-scheme: dark)');
  media.addListener(update);
  window.addEventListener(themeChangeEvent, update);
  window.addEventListener('storage', update);
  return () => {
    media.removeListener(update);
    window.removeEventListener(themeChangeEvent, update);
    window.removeEventListener('storage', update);
  };
}

export const useTheme = () => ({
  theme: useSyncExternalStore(subscribeTheme, currentTheme),
  reloadTheme: () => window.dispatchEvent(new Event(themeChangeEvent)),
});
