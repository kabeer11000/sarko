// UA Client Hints (NavigatorUAData), shared by pages and workers: evaluated right after
// jsdom::navigator_globals, read (and deleted) by conform.js / web/worker.js, which expose it
// in secure contexts only.
(function () {
  'use strict';
  const g = globalThis;
  const ver = (/Chrome\/(\d+)/.exec(g.__sarko_ua) || [, '159'])[1];
  const platform = /Win/.test(g.__sarko_platform) ? 'Windows' : /Mac/.test(g.__sarko_platform) ? 'macOS' : /Linux/.test(g.__sarko_platform) ? 'Linux' : '';
  // Must equal the sec-ch-ua request header (src/net.rs): sites compare the two.
  const brands = () => Object.freeze([{ brand: 'Chromium', version: ver }, { brand: 'Not_A Brand', version: '24' }].map(Object.freeze));
  const list = brands();
  const key = {};
  class NavigatorUAData {
    constructor(k) { if (k !== key) throw new TypeError('Illegal constructor'); }
    get brands() { return list; }
    get mobile() { return false; }
    get platform() { return platform; }
    toJSON() { return { brands: brands(), mobile: false, platform }; }
    getHighEntropyValues(hints) {
      if (arguments.length < 1) return Promise.reject(new TypeError('1 argument required, but only 0 present.'));
      const all = { architecture: 'x86', bitness: '64', model: '', platformVersion: platform === 'Windows' ? '15.0.0' : '', uaFullVersion: ver + '.0.0.0', fullVersionList: brands().map((b) => ({ brand: b.brand, version: b.version + '.0.0.0' })), wow64: false, formFactors: ['Desktop'] };
      const out = this.toJSON();
      try {
        for (const h of Array.from(hints)) if (Object.hasOwn(all, h)) out[h] = all[h];
      } catch (e) {
        return Promise.reject(e);
      }
      return Promise.resolve(out);
    }
  }
  for (const k of ['brands', 'mobile', 'platform', 'toJSON', 'getHighEntropyValues']) Object.defineProperty(NavigatorUAData.prototype, k, { enumerable: true });
  Object.defineProperty(NavigatorUAData.prototype, Symbol.toStringTag, { value: 'NavigatorUAData', configurable: true });
  Object.defineProperty(g, '__sarko_uadata', { value: { data: new NavigatorUAData(key), NavigatorUAData }, configurable: true });
})();
