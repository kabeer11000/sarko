// Intl for the QuickJS backend (lazily evaluated by web.js as the body of function (N, OP)).
// QuickJS ships no Intl and many bundles (React Intl / FormatJS, Chart.js, date libraries)
// refuse to start without it. Compact, en-first implementation: English names everywhere,
// per-locale separators, date order and hour cycle for common locales, CLDR plural rules for
// common languages, fixed-offset and rule-based (US/EU/AU/NZ DST) time zones for the common
// IANA names. ponytail: no CLDR data beyond these tables; the SpiderMonkey backend brings
// real ICU Intl.
'use strict';

// ------------------------------------------------------------------------- locales
// sep: [decimal, group]; dmy/ymd: date order; h24: 24-hour clock by default; ds: date separator.
const LOCALES = {
  en: { sep: ['.', ','] }, 'en-GB': { sep: ['.', ','], dmy: 1, h24: 1 }, 'en-IN': { sep: ['.', ','], dmy: 1, indian: 1 },
  'en-PK': { sep: ['.', ','], dmy: 1 }, 'en-AU': { sep: ['.', ','], dmy: 1 }, 'en-CA': { sep: ['.', ','], ymd: 1, ds: '-' },
  ur: { sep: ['.', ','], dmy: 1 }, hi: { sep: ['.', ','], dmy: 1, indian: 1 }, bn: { sep: ['.', ','], dmy: 1, indian: 1 },
  de: { sep: [',', '.'], dmy: 1, h24: 1, ds: '.' }, fr: { sep: [',', ' '], dmy: 1, h24: 1 }, es: { sep: [',', '.'], dmy: 1, h24: 1 },
  it: { sep: [',', '.'], dmy: 1, h24: 1 }, pt: { sep: [',', '.'], dmy: 1, h24: 1 }, nl: { sep: [',', '.'], dmy: 1, h24: 1, ds: '-' },
  ru: { sep: [',', ' '], dmy: 1, h24: 1, ds: '.' }, uk: { sep: [',', ' '], dmy: 1, h24: 1, ds: '.' }, pl: { sep: [',', ' '], dmy: 1, h24: 1, ds: '.' },
  tr: { sep: [',', '.'], dmy: 1, h24: 1, ds: '.' }, sv: { sep: [',', ' '], ymd: 1, h24: 1, ds: '-' }, ar: { sep: ['.', ','], dmy: 1 },
  ja: { sep: ['.', ','], ymd: 1, h24: 1 }, zh: { sep: ['.', ','], ymd: 1, h24: 1 }, ko: { sep: ['.', ','], ymd: 1, ds: '. ' },
  id: { sep: [',', '.'], dmy: 1, h24: 1 }, vi: { sep: [',', '.'], dmy: 1, h24: 1 }, fa: { sep: ['.', ','], ymd: 1, h24: 1 },
};
function canonical(tag) {
  if (tag && typeof tag === 'object' && tag.baseName) tag = tag.toString();
  const p = String(tag).replace(/_/g, '-').split('-').filter(Boolean);
  if (!p.length || !/^[a-zA-Z]{2,8}$/.test(p[0])) throw new RangeError('Incorrect locale information provided');
  return p.map((x, i) => (i === 0 ? x.toLowerCase() : x.length === 4 && /^[a-z]+$/i.test(x) ? x[0].toUpperCase() + x.slice(1).toLowerCase() : x.length <= 3 ? x.toUpperCase() : x.toLowerCase())).join('-');
}
const getCanonicalLocales = (l) => (l === undefined ? [] : [...new Set([].concat(l).map(canonical))]);
const DEFAULT = 'en-US';
function resolve(locales) {
  const list = getCanonicalLocales(locales);
  return list.length ? list[0].replace(/-u-.*$/, '') : DEFAULT;
}
function data(loc) {
  const [lang, ...rest] = loc.split('-');
  const region = rest.find((x) => /^[A-Z]{2}$|^\d{3}$/.test(x));
  return Object.assign({ lang, region }, LOCALES.en, LOCALES[lang] || {}, LOCALES[lang + '-' + region] || {});
}
const supportedLocalesOf = (l) => getCanonicalLocales(l);

// ------------------------------------------------------------------------- numbers
const CURRENCY = { USD: ['$', 'US dollar'], EUR: ['€', 'euro'], GBP: ['£', 'British pound'], JPY: ['¥', 'Japanese yen', 0], INR: ['₹', 'Indian rupee'], PKR: ['PKR', 'Pakistani rupee'], CNY: ['CN¥', 'Chinese yuan'], CAD: ['CA$', 'Canadian dollar'], AUD: ['A$', 'Australian dollar'], KRW: ['₩', 'South Korean won', 0], BRL: ['R$', 'Brazilian real'], MXN: ['MX$', 'Mexican peso'], CHF: ['CHF', 'Swiss franc'], SAR: ['SAR', 'Saudi riyal'], AED: ['AED', 'UAE dirham'], RUB: ['RUB', 'Russian ruble'], TRY: ['TRY', 'Turkish lira'], BDT: ['BDT', 'Bangladeshi taka'] };
const UNITS = { kilometer: ['km', 'kilometer'], meter: ['m', 'meter'], centimeter: ['cm', 'centimeter'], millimeter: ['mm', 'millimeter'], mile: ['mi', 'mile'], foot: ['ft', 'foot', 'feet'], inch: ['in', 'inch', 'inches'], kilogram: ['kg', 'kilogram'], gram: ['g', 'gram'], pound: ['lb', 'pound'], liter: ['L', 'liter'], milliliter: ['mL', 'milliliter'], second: ['sec', 'second'], minute: ['min', 'minute'], hour: ['hr', 'hour'], day: ['day', 'day'], week: ['wk', 'week'], month: ['mth', 'month'], year: ['yr', 'year'], millisecond: ['ms', 'millisecond'], percent: ['%', 'percent'], byte: ['byte', 'byte'], kilobyte: ['kB', 'kilobyte'], megabyte: ['MB', 'megabyte'], gigabyte: ['GB', 'gigabyte'], terabyte: ['TB', 'terabyte'], bit: ['bit', 'bit'], celsius: ['°C', 'degree Celsius', 'degrees Celsius'], fahrenheit: ['°F', 'degree Fahrenheit', 'degrees Fahrenheit'], 'kilometer-per-hour': ['km/h', 'kilometer per hour', 'kilometers per hour'], 'mile-per-hour': ['mph', 'mile per hour', 'miles per hour'] };
const COMPACT = [['', ''], ['K', ' thousand'], ['M', ' million'], ['B', ' billion'], ['T', ' trillion']];

function group(int, d, o) {
  const g = o.useGrouping;
  if (g === false || g === 'false' || (g === 'min2' && int.length < 5)) return [int];
  if (int.length <= 3) return [int];
  const out = [];
  let rest = int;
  out.unshift(rest.slice(-3));
  rest = rest.slice(0, -3);
  const size = d.indian ? 2 : 3;
  while (rest.length) { out.unshift(rest.slice(-size)); rest = rest.slice(0, -size); }
  return out;
}
function round(abs, o, minF, maxF) {
  if (o.maximumSignificantDigits !== undefined || o.minimumSignificantDigits !== undefined) {
    const maxS = Math.min(o.maximumSignificantDigits ?? 21, 21), minS = o.minimumSignificantDigits ?? 1;
    if (abs === 0) return ['0', '0'.repeat(Math.max(0, minS - 1))];
    let s = String(Number(abs.toPrecision(maxS)));
    if (/e/.test(s)) s = Number(s).toFixed(20).replace(/0+$/, '').replace(/\.$/, '');
    let [i, f = ''] = s.split('.');
    while ((i + f).replace(/^0+/, '').length < minS) f += '0';
    return [i, f];
  }
  const s = abs < 1e21 ? abs.toFixed(Math.min(maxF, 100)) : String(abs);
  let [i, f = ''] = s.split('.');
  while (f.length > minF && f.endsWith('0')) f = f.slice(0, -1);
  return [i, f];
}
class NumberFormat {
  constructor(locales, options) {
    const o = Object.assign({}, options);
    this._loc = resolve(locales);
    this._d = data(this._loc);
    const style = o.style || 'decimal';
    if (style === 'currency' && !o.currency) throw new TypeError('Currency code is required with currency style.');
    const cur = o.currency ? String(o.currency).toUpperCase() : undefined;
    const curDigits = cur && CURRENCY[cur] && CURRENCY[cur][2] !== undefined ? CURRENCY[cur][2] : 2;
    const defMin = style === 'currency' ? curDigits : 0;
    const defMax = style === 'currency' ? curDigits : style === 'percent' ? 0 : 3;
    let minF = o.minimumFractionDigits !== undefined ? +o.minimumFractionDigits : undefined;
    let maxF = o.maximumFractionDigits !== undefined ? +o.maximumFractionDigits : undefined;
    if (minF === undefined) minF = Math.min(defMin, maxF ?? defMin);
    if (maxF === undefined) maxF = Math.max(defMax, minF);
    if (minF > maxF) throw new RangeError('maximumFractionDigits value is out of range.');
    this._o = { locale: this._loc, numberingSystem: 'latn', style, currency: cur, currencyDisplay: o.currencyDisplay || 'symbol', currencySign: o.currencySign || 'standard', unit: o.unit, unitDisplay: o.unitDisplay || 'short', minimumIntegerDigits: +o.minimumIntegerDigits || 1, minimumFractionDigits: minF, maximumFractionDigits: maxF, minimumSignificantDigits: o.minimumSignificantDigits, maximumSignificantDigits: o.maximumSignificantDigits, useGrouping: o.useGrouping === undefined ? (o.notation === 'compact' ? 'min2' : 'auto') : o.useGrouping, notation: o.notation || 'standard', compactDisplay: o.compactDisplay || 'short', signDisplay: o.signDisplay || 'auto', roundingMode: o.roundingMode || 'halfExpand' };
    this._explicit = o.minimumFractionDigits !== undefined || o.maximumFractionDigits !== undefined || o.maximumSignificantDigits !== undefined;
  }
  get format() { return this._f || (this._f = (x) => this.formatToParts(x).map((p) => p.value).join('')); }
  formatToParts(x) {
    const o = this._o, d = this._d;
    let v = typeof x === 'bigint' ? Number(x) : typeof x === 'string' ? Number(x.trim() || 0) : Number(x);
    const parts = [];
    const neg = v < 0 || Object.is(v, -0);
    if (o.style === 'percent') v *= 100;
    let abs = Math.abs(v);
    let suffix = null;
    if (Number.isFinite(abs) && o.notation === 'compact') {
      let k = 0;
      while (k < 4 && abs >= 1000) { abs /= 1000; k++; }
      if (!this._explicit) {
        abs = abs < 10 ? Math.round(abs * 10) / 10 : Math.round(abs);
        if (abs >= 1000 && k < 4) { abs /= 1000; k++; }
      }
      if (k) suffix = o.compactDisplay === 'long' ? COMPACT[k][1] : COMPACT[k][0];
    }
    const sign = o.signDisplay;
    const isZero = abs === 0;
    if ((neg && sign !== 'never' && !(isZero && (sign === 'auto' || sign === 'exceptZero' || sign === 'negative'))) || (neg && !isZero && sign === 'negative')) parts.push({ type: 'minusSign', value: '-' });
    else if ((sign === 'always') || (sign === 'exceptZero' && !isZero)) parts.push({ type: 'plusSign', value: '+' });
    const cur = o.currency, cd = o.currencyDisplay;
    const curText = cur ? (cd === 'code' ? cur : cd === 'name' ? null : (CURRENCY[cur] ? (cd === 'narrowSymbol' && CURRENCY[cur][0].length > 1 && /[^A-Z]/.test(CURRENCY[cur][0]) ? CURRENCY[cur][0].replace(/^[A-Z]+/, '') : CURRENCY[cur][0]) : cur)) : null;
    const curBefore = o.style === 'currency' && curText && d.sep[0] === '.';
    if (curBefore) { parts.push({ type: 'currency', value: curText }); if (/^[A-Z]{3}$/.test(curText)) parts.push({ type: 'literal', value: ' ' }); }
    if (Number.isNaN(abs)) parts.push({ type: 'nan', value: 'NaN' });
    else if (!Number.isFinite(abs)) parts.push({ type: 'infinity', value: '∞' });
    else if (o.notation === 'scientific' || o.notation === 'engineering') {
      let e = abs === 0 ? 0 : Math.floor(Math.log10(abs));
      if (o.notation === 'engineering') e -= ((e % 3) + 3) % 3;
      const [i, f] = round(abs / Math.pow(10, e), o, 0, this._explicit ? o.maximumFractionDigits : 3);
      parts.push({ type: 'integer', value: i });
      if (f) parts.push({ type: 'decimal', value: d.sep[0] }, { type: 'fraction', value: f });
      parts.push({ type: 'exponentSeparator', value: 'E' }, { type: 'exponentInteger', value: String(e) });
    } else {
      let [i, f] = round(abs, o, suffix && !this._explicit ? 0 : o.minimumFractionDigits, suffix && !this._explicit ? 1 : o.maximumFractionDigits);
      while (i.length < o.minimumIntegerDigits) i = '0' + i;
      group(i, d, o).forEach((g, k) => { if (k) parts.push({ type: 'group', value: d.sep[1] }); parts.push({ type: 'integer', value: g }); });
      if (f) parts.push({ type: 'decimal', value: d.sep[0] }, { type: 'fraction', value: f });
    }
    if (suffix) parts.push(...(suffix.startsWith(' ') ? [{ type: 'literal', value: ' ' }, { type: 'compact', value: suffix.slice(1) }] : [{ type: 'compact', value: suffix }]));
    if (o.style === 'percent') parts.push(...(d.sep[0] === ',' ? [{ type: 'literal', value: ' ' }] : []), { type: 'percentSign', value: '%' });
    if (o.style === 'currency' && !curBefore) {
      if (cd === 'name') parts.push({ type: 'literal', value: ' ' }, { type: 'currency', value: CURRENCY[cur] ? CURRENCY[cur][1] + (abs === 1 ? '' : 's') : cur });
      else parts.push({ type: 'literal', value: ' ' }, { type: 'currency', value: curText });
    }
    if (o.style === 'unit' && o.unit) {
      const u = UNITS[o.unit] || [o.unit, o.unit];
      if (o.unitDisplay === 'long') parts.push({ type: 'literal', value: ' ' }, { type: 'unit', value: abs === 1 ? u[1] : u[2] || u[1] + 's' });
      else if (o.unitDisplay === 'narrow' || u[0] === '%') parts.push({ type: 'unit', value: u[0] });
      else parts.push({ type: 'literal', value: ' ' }, { type: 'unit', value: u[0] });
    }
    return parts;
  }
  formatRange(a, b) { return this.format(a) + '–' + this.format(b); }
  formatRangeToParts(a, b) { return [...this.formatToParts(a).map((p) => Object.assign(p, { source: 'startRange' })), { type: 'literal', value: '–', source: 'shared' }, ...this.formatToParts(b).map((p) => Object.assign(p, { source: 'endRange' }))]; }
  resolvedOptions() { const r = {}; for (const [k, v] of Object.entries(this._o)) if (v !== undefined) r[k] = v; return r; }
}

// ------------------------------------------------------------------------- time zones
const nthSunday = (y, m, n) => {
  if (n > 0) { const first = new Date(Date.UTC(y, m, 1)).getUTCDay(); return 1 + ((7 - first) % 7) + (n - 1) * 7; }
  const last = new Date(Date.UTC(y, m + 1, 0));
  return last.getUTCDate() - last.getUTCDay();
};
// DST rules: (utc ms, standard offset minutes, year) -> in DST?
const DST = {
  US: (t, off, y) => t >= Date.UTC(y, 2, nthSunday(y, 2, 2), 2) - off * 6e4 && t < Date.UTC(y, 10, nthSunday(y, 10, 1), 1) - off * 6e4,
  EU: (t, off, y) => t >= Date.UTC(y, 2, nthSunday(y, 2, -1), 1) && t < Date.UTC(y, 9, nthSunday(y, 9, -1), 1),
  AU: (t, off, y) => t < Date.UTC(y, 3, nthSunday(y, 3, 1), 2) - off * 6e4 || t >= Date.UTC(y, 9, nthSunday(y, 9, 1), 2) - off * 6e4,
  NZ: (t, off, y) => t < Date.UTC(y, 3, nthSunday(y, 3, 1), 2) - off * 6e4 || t >= Date.UTC(y, 8, nthSunday(y, 8, -1), 2) - off * 6e4,
};
// name -> [standard offset in minutes, DST rule, standard abbreviation, daylight abbreviation]
const ZONES = {
  UTC: [0], 'Etc/UTC': [0], GMT: [0], 'Etc/GMT': [0],
  'America/New_York': [-300, 'US', 'EST', 'EDT'], 'America/Detroit': [-300, 'US', 'EST', 'EDT'], 'America/Toronto': [-300, 'US', 'EST', 'EDT'],
  'America/Chicago': [-360, 'US', 'CST', 'CDT'], 'America/Denver': [-420, 'US', 'MST', 'MDT'], 'America/Phoenix': [-420, null, 'MST'],
  'America/Los_Angeles': [-480, 'US', 'PST', 'PDT'], 'America/Vancouver': [-480, 'US', 'PST', 'PDT'], 'America/Anchorage': [-540, 'US', 'AKST', 'AKDT'],
  'Pacific/Honolulu': [-600, null, 'HST'], 'America/Mexico_City': [-360], 'America/Sao_Paulo': [-180], 'America/Argentina/Buenos_Aires': [-180], 'America/Bogota': [-300], 'America/Lima': [-300],
  'Europe/London': [0, 'EU'], 'Europe/Dublin': [0, 'EU'], 'Europe/Lisbon': [0, 'EU'],
  'Europe/Paris': [60, 'EU'], 'Europe/Berlin': [60, 'EU'], 'Europe/Madrid': [60, 'EU'], 'Europe/Rome': [60, 'EU'], 'Europe/Amsterdam': [60, 'EU'], 'Europe/Brussels': [60, 'EU'], 'Europe/Vienna': [60, 'EU'], 'Europe/Zurich': [60, 'EU'], 'Europe/Stockholm': [60, 'EU'], 'Europe/Oslo': [60, 'EU'], 'Europe/Copenhagen': [60, 'EU'], 'Europe/Warsaw': [60, 'EU'], 'Europe/Prague': [60, 'EU'], 'Europe/Budapest': [60, 'EU'], 'Africa/Lagos': [60],
  'Europe/Athens': [120, 'EU'], 'Europe/Helsinki': [120, 'EU'], 'Europe/Kiev': [120, 'EU'], 'Europe/Kyiv': [120, 'EU'], 'Europe/Bucharest': [120, 'EU'], 'Africa/Johannesburg': [120], 'Africa/Cairo': [120],
  'Europe/Istanbul': [180], 'Europe/Moscow': [180], 'Asia/Riyadh': [180], 'Africa/Nairobi': [180], 'Asia/Baghdad': [180], 'Asia/Tehran': [210],
  'Asia/Dubai': [240], 'Asia/Karachi': [300], 'Asia/Tashkent': [300], 'Asia/Kolkata': [330], 'Asia/Calcutta': [330], 'Asia/Colombo': [330], 'Asia/Kathmandu': [345], 'Asia/Dhaka': [360],
  'Asia/Bangkok': [420], 'Asia/Jakarta': [420], 'Asia/Ho_Chi_Minh': [420], 'Asia/Shanghai': [480], 'Asia/Hong_Kong': [480], 'Asia/Singapore': [480], 'Asia/Taipei': [480], 'Asia/Manila': [480], 'Australia/Perth': [480],
  'Asia/Tokyo': [540], 'Asia/Seoul': [540], 'Australia/Brisbane': [600], 'Australia/Sydney': [600, 'AU'], 'Australia/Melbourne': [600, 'AU'], 'Australia/Adelaide': [570, 'AU'], 'Pacific/Auckland': [720, 'NZ'],
};
for (const k of Object.keys(ZONES)) ZONES[k.toLowerCase()] = ZONES[k];
function zoneName(tz) {
  if (tz === undefined) return null;
  const s = String(tz);
  const z = ZONES[s] || ZONES[s.toLowerCase()];
  if (z) return Object.keys(ZONES).find((k) => ZONES[k] === z && k.toLowerCase() !== k || k === 'UTC' && z === ZONES.UTC) || s;
  if (/^Etc\/GMT[+-]\d{1,2}$/i.test(s) || /^[+-]\d{2}:?\d{2}$/.test(s)) return s;
  throw new RangeError('Invalid time zone specified: ' + s);
}
// Offset (minutes east of UTC) of zone `tz` at utc ms `t`; null tz = the system zone.
function offsetAt(tz, t) {
  if (tz === null) return -new Date(t).getTimezoneOffset();
  const z = ZONES[tz] || ZONES[tz.toLowerCase()];
  if (z) return z[0] + (z[1] && DST[z[1]](t, z[0], new Date(t).getUTCFullYear()) ? 60 : 0);
  let m = /^Etc\/GMT([+-])(\d{1,2})$/i.exec(tz);
  if (m) return (m[1] === '+' ? -1 : 1) * m[2] * 60;
  m = /^([+-])(\d{2}):?(\d{2})$/.exec(tz);
  return m ? (m[1] === '-' ? -1 : 1) * (m[2] * 60 + +m[3]) : 0;
}
function localZoneName() {
  const off = -new Date().getTimezoneOffset();
  if (off === 0) return 'UTC';
  const exact = Object.keys(ZONES).find((k) => k.includes('/') && k.toLowerCase() !== k && ZONES[k][0] === off && !ZONES[k][1]);
  return exact || (off % 60 === 0 ? 'Etc/GMT' + (off > 0 ? '-' : '+') + Math.abs(off / 60) : 'UTC');
}
const gmt = (off) => (off === 0 ? 'GMT' : 'GMT' + (off > 0 ? '+' : '-') + Math.floor(Math.abs(off) / 60) + (Math.abs(off) % 60 ? ':' + String(Math.abs(off) % 60).padStart(2, '0') : ''));

// ------------------------------------------------------------------------- dates
const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];
const DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
const FIELDS = ['weekday', 'era', 'year', 'month', 'day', 'dayPeriod', 'hour', 'minute', 'second', 'fractionalSecondDigits', 'timeZoneName'];
const STYLES = {
  date: { full: { weekday: 'long', year: 'numeric', month: 'long', day: 'numeric' }, long: { year: 'numeric', month: 'long', day: 'numeric' }, medium: { year: 'numeric', month: 'short', day: 'numeric' }, short: { year: '2-digit', month: 'numeric', day: 'numeric' } },
  time: { full: { hour: 'numeric', minute: '2-digit', second: '2-digit', timeZoneName: 'long' }, long: { hour: 'numeric', minute: '2-digit', second: '2-digit', timeZoneName: 'short' }, medium: { hour: 'numeric', minute: '2-digit', second: '2-digit' }, short: { hour: 'numeric', minute: '2-digit' } },
};
// defaults: 'date' | 'time' | 'all' (toLocale*String and the constructor's ToDateTimeOptions).
function dtOptions(options, required, defaults) {
  const o = Object.assign({}, options);
  if (o.dateStyle || o.timeStyle) {
    if (FIELDS.some((f) => f !== 'timeZoneName' && o[f] !== undefined)) throw new TypeError("Can't set option with dateStyle/timeStyle");
    return o;
  }
  const hasDate = ['weekday', 'year', 'month', 'day'].some((f) => o[f] !== undefined);
  const hasTime = ['dayPeriod', 'hour', 'minute', 'second', 'fractionalSecondDigits'].some((f) => o[f] !== undefined);
  if ((required === 'date' || required === 'any') && (defaults === 'date' || defaults === 'all') && !hasDate && !hasTime) Object.assign(o, { year: 'numeric', month: 'numeric', day: 'numeric' });
  if ((required === 'time' || required === 'any') && (defaults === 'time' || defaults === 'all') && !hasDate && !hasTime) Object.assign(o, { hour: 'numeric', minute: 'numeric', second: 'numeric' });
  if (required === 'date' && !hasDate && !hasTime && defaults === 'date') Object.assign(o, { year: 'numeric', month: 'numeric', day: 'numeric' });
  if (required === 'time' && !hasTime && !hasDate && defaults === 'time') Object.assign(o, { hour: 'numeric', minute: 'numeric', second: 'numeric' });
  return o;
}
class DateTimeFormat {
  constructor(locales, options, required = 'any', defaults = 'date') {
    this._loc = resolve(locales);
    this._d = data(this._loc);
    const o = dtOptions(options, required, defaults);
    this._tz = o.timeZone === undefined ? null : zoneName(o.timeZone);
    const hc = o.hourCycle || (o.hour12 === undefined ? (this._d.h24 ? 'h23' : 'h12') : o.hour12 ? 'h12' : 'h23');
    this._o = o;
    this._hc = hc;
  }
  get format() { return this._f || (this._f = (d) => this.formatToParts(d).map((p) => p.value).join('')); }
  formatToParts(input) {
    const t = input === undefined ? Date.now() : +(input instanceof Date ? input : new Date(input));
    if (!Number.isFinite(t)) throw new RangeError('Invalid time value');
    const so = this._o, d = this._d;
    const o = Object.assign({}, so.dateStyle ? STYLES.date[so.dateStyle] : {}, so.timeStyle ? STYLES.time[so.timeStyle] : {}, so.dateStyle || so.timeStyle ? {} : so);
    const off = offsetAt(this._tz, t);
    const z = new Date(t + off * 6e4);
    const Y = z.getUTCFullYear(), M = z.getUTCMonth(), D = z.getUTCDate(), W = z.getUTCDay(), h = z.getUTCHours(), m = z.getUTCMinutes(), s = z.getUTCSeconds(), ms = z.getUTCMilliseconds();
    const pad = (v, two) => (two ? String(v).padStart(2, '0') : String(v));
    const date = [], time = [];
    const lit = (arr, v) => arr.push({ type: 'literal', value: v });
    const textMonth = o.month && !['numeric', '2-digit'].includes(o.month);
    const month = o.month === 'long' ? MONTHS[M] : o.month === 'short' ? MONTHS[M].slice(0, 3) : o.month === 'narrow' ? MONTHS[M][0] : pad(M + 1, o.month === '2-digit');
    const day = pad(D, o.day === '2-digit');
    const year = o.year === '2-digit' ? pad(Y % 100, true) : String(Y);
    if (textMonth) {
      const seq = d.dmy || d.ymd ? [['day', o.day && day], ['month', month], ['year', o.year && year]] : [['month', month], ['day', o.day && day], ['year', o.year && year]];
      const xs = seq.filter((x) => x[1]);
      xs.forEach(([type, value], i) => {
        if (i) lit(date, !(d.dmy || d.ymd) && type === 'year' && xs[i - 1][0] === 'day' ? ', ' : ' ');
        date.push({ type, value });
      });
    } else {
      const seq = d.ymd ? [['year', o.year && year], ['month', o.month && month], ['day', o.day && day]] : d.dmy ? [['day', o.day && day], ['month', o.month && month], ['year', o.year && year]] : [['month', o.month && month], ['day', o.day && day], ['year', o.year && year]];
      seq.filter((x) => x[1]).forEach(([type, value], i) => { if (i) lit(date, d.ds || '/'); date.push({ type, value }); });
    }
    if (o.weekday) {
      const w = o.weekday === 'long' ? DAYS[W] : o.weekday === 'short' ? DAYS[W].slice(0, 3) : DAYS[W][0];
      if (date.length) date.unshift({ type: 'weekday', value: w }, { type: 'literal', value: ', ' });
      else date.push({ type: 'weekday', value: w });
    }
    if (o.hour || o.minute || o.second || o.fractionalSecondDigits) {
      const h12 = this._hc === 'h12' || this._hc === 'h11';
      if (o.hour) {
        let hv = h12 ? (this._hc === 'h11' ? h % 12 : h % 12 || 12) : this._hc === 'h24' ? h || 24 : h;
        time.push({ type: 'hour', value: pad(hv, o.hour === '2-digit' || (!h12 && (o.minute || o.second))) });
      }
      if (o.minute) { if (time.length) lit(time, ':'); time.push({ type: 'minute', value: pad(m, !!o.hour || o.minute === '2-digit') }); }
      if (o.second) { if (time.length) lit(time, ':'); time.push({ type: 'second', value: pad(s, !!(o.hour || o.minute) || o.second === '2-digit') }); }
      if (o.fractionalSecondDigits) { lit(time, '.'); time.push({ type: 'fractionalSecond', value: String(ms).padStart(3, '0').slice(0, +o.fractionalSecondDigits) }); }
      if (o.hour && h12) { lit(time, ' '); time.push({ type: 'dayPeriod', value: h < 12 ? 'AM' : 'PM' }); }
    }
    if (o.timeZoneName) {
      const z2 = this._tz && (ZONES[this._tz] || ZONES[this._tz.toLowerCase()]);
      const dst = z2 && z2[1] && off !== z2[0];
      const abbr = this._tz && /^(utc|etc\/utc|gmt|etc\/gmt)$/i.test(this._tz) ? 'UTC' : z2 && z2[2] ? (dst ? z2[3] : z2[2]) : gmt(off);
      const name = o.timeZoneName === 'long' && abbr === 'UTC' ? 'Coordinated Universal Time' : abbr;
      lit(time.length ? time : date, ' ');
      (time.length ? time : date).push({ type: 'timeZoneName', value: name });
    }
    if (date.length && time.length) return [...date, { type: 'literal', value: so.dateStyle === 'full' || so.dateStyle === 'long' ? ' at ' : ', ' }, ...time];
    return date.length ? date : time;
  }
  formatRange(a, b) { return this.format(a) + ' – ' + this.format(b); }
  formatRangeToParts(a, b) { return [...this.formatToParts(a), { type: 'literal', value: ' – ' }, ...this.formatToParts(b)]; }
  resolvedOptions() {
    const r = { locale: this._loc, calendar: 'gregory', numberingSystem: 'latn', timeZone: this._tz || localZoneName() };
    if (this._o.hour || this._o.timeStyle) { r.hourCycle = this._hc; r.hour12 = this._hc === 'h12' || this._hc === 'h11'; }
    for (const f of FIELDS) if (this._o[f] !== undefined) r[f] = this._o[f];
    for (const f of ['dateStyle', 'timeStyle']) if (this._o[f]) r[f] = this._o[f];
    return r;
  }
}

// ------------------------------------------------------------------------- plurals
const opsOf = (n) => { const s = String(Math.abs(n)); const [i, f = ''] = s.split('.'); return { n: Math.abs(n), i: +i, v: f.length }; };
const PLURAL = {
  en: ({ i, v }) => (i === 1 && v === 0 ? 'one' : 'other'),
  fr: ({ i }) => (i === 0 || i === 1 ? 'one' : 'other'),
  ru: ({ i, v }) => (v ? 'other' : i % 10 === 1 && i % 100 !== 11 ? 'one' : i % 10 >= 2 && i % 10 <= 4 && (i % 100 < 12 || i % 100 > 14) ? 'few' : 'many'),
  pl: ({ i, v }) => (v ? 'other' : i === 1 ? 'one' : i % 10 >= 2 && i % 10 <= 4 && (i % 100 < 12 || i % 100 > 14) ? 'few' : 'many'),
  cs: ({ i, v }) => (v ? 'many' : i === 1 ? 'one' : i >= 2 && i <= 4 ? 'few' : 'other'),
  ar: ({ n }) => (n === 0 ? 'zero' : n === 1 ? 'one' : n === 2 ? 'two' : n % 100 >= 3 && n % 100 <= 10 ? 'few' : n % 100 >= 11 && n % 100 <= 99 ? 'many' : 'other'),
  none: () => 'other',
};
const PLURAL_LANG = { fr: 'fr', hi: 'fr', bn: 'fr', fa: 'fr', pt: 'fr', ru: 'ru', uk: 'ru', be: 'ru', pl: 'pl', cs: 'cs', sk: 'cs', ar: 'ar', ja: 'none', zh: 'none', ko: 'none', th: 'none', vi: 'none', id: 'none', ms: 'none' };
const CATS = { en: ['one', 'other'], fr: ['one', 'other'], ru: ['one', 'few', 'many', 'other'], pl: ['one', 'few', 'many', 'other'], cs: ['one', 'few', 'many', 'other'], ar: ['zero', 'one', 'two', 'few', 'many', 'other'], none: ['other'] };
class PluralRules {
  constructor(locales, options) {
    this._loc = resolve(locales);
    const lang = this._loc.split('-')[0];
    this._type = (options && options.type) || 'cardinal';
    this._rule = this._type === 'ordinal' ? (lang === 'en' ? 'en-ord' : 'none') : PLURAL_LANG[lang] === 'fr' && this._loc === 'pt-PT' ? 'en' : PLURAL_LANG[lang] || 'en';
    this._nf = new NumberFormat(this._loc, Object.assign({ useGrouping: false }, options));
  }
  select(n) {
    n = Number(n);
    if (!Number.isFinite(n)) return 'other';
    const p = opsOf(Number(this._nf.format(n).replace(',', '.')));
    if (this._rule === 'en-ord') { const k = p.i % 10, h = p.i % 100; return k === 1 && h !== 11 ? 'one' : k === 2 && h !== 12 ? 'two' : k === 3 && h !== 13 ? 'few' : 'other'; }
    return PLURAL[this._rule](p);
  }
  selectRange(a, b) { return this.select(b); }
  resolvedOptions() { return { locale: this._loc, type: this._type, pluralCategories: this._rule === 'en-ord' ? ['few', 'one', 'two', 'other'] : CATS[this._rule].slice(), minimumIntegerDigits: 1, minimumFractionDigits: 0, maximumFractionDigits: 3 }; }
}

// ------------------------------------------------------------------------- collation, lists, relative time
const strip = (s) => s.normalize('NFD').replace(/[̀-ͯ]/g, '');
class Collator {
  constructor(locales, options) {
    this._loc = resolve(locales);
    const o = options || {};
    this._o = { locale: this._loc, usage: o.usage || 'sort', sensitivity: o.sensitivity || 'variant', ignorePunctuation: !!o.ignorePunctuation, collation: 'default', numeric: !!o.numeric, caseFirst: o.caseFirst || 'false' };
  }
  get compare() {
    return this._c || (this._c = (a, b) => {
      const o = this._o;
      let x = String(a), y = String(b);
      if (o.ignorePunctuation) { x = x.replace(/[\p{P}\s]/gu, ''); y = y.replace(/[\p{P}\s]/gu, ''); }
      const prim = (s) => strip(s).toLowerCase();
      const cmpStr = (p, q) => {
        if (o.numeric) {
          const pa = p.match(/\d+|\D+/g) || [], qa = q.match(/\d+|\D+/g) || [];
          for (let i = 0; i < Math.min(pa.length, qa.length); i++) {
            const dn = /^\d/.test(pa[i]) && /^\d/.test(qa[i]) ? Number(pa[i]) - Number(qa[i]) : 0;
            if (dn) return dn < 0 ? -1 : 1;
            if (!/^\d/.test(pa[i]) || !/^\d/.test(qa[i])) { if (pa[i] !== qa[i]) return pa[i] < qa[i] ? -1 : 1; }
          }
          return pa.length === qa.length ? 0 : pa.length < qa.length ? -1 : 1;
        }
        return p === q ? 0 : p < q ? -1 : 1;
      };
      const c = cmpStr(prim(x), prim(y));
      if (c || o.sensitivity === 'base') return c;
      if (o.sensitivity !== 'case') { const acc = cmpStr(x.normalize('NFD').toLowerCase(), y.normalize('NFD').toLowerCase()); if (acc) return acc; }
      if (o.sensitivity === 'accent') return 0;
      const cs = cmpStr(strip(x), strip(y));
      return o.caseFirst === 'upper' ? cs : -cs;
    });
  }
  resolvedOptions() { return Object.assign({}, this._o); }
}
class ListFormat {
  constructor(locales, options) { this._loc = resolve(locales); this._o = Object.assign({ type: 'conjunction', style: 'long' }, options); }
  formatToParts(list) {
    const a = [...list].map(String), o = this._o, out = [];
    const last = o.type === 'unit' ? (o.style === 'narrow' ? ' ' : ', ') : (a.length > 2 ? ', ' : ' ') + (o.type === 'disjunction' ? 'or ' : o.style === 'long' ? 'and ' : '& ');
    a.forEach((x, i) => {
      if (i) out.push({ type: 'literal', value: i === a.length - 1 ? (o.type === 'unit' && o.style === 'narrow' ? ' ' : last) : o.type === 'unit' && o.style === 'narrow' ? ' ' : ', ' });
      out.push({ type: 'element', value: x });
    });
    return out;
  }
  format(list) { return this.formatToParts(list).map((p) => p.value).join(''); }
  resolvedOptions() { return Object.assign({ locale: this._loc }, this._o); }
}
const RT_SHORT = { year: 'yr.', quarter: 'qtr.', month: 'mo.', week: 'wk.', day: 'day', hour: 'hr.', minute: 'min.', second: 'sec.' };
const RT_AUTO = { day: { '-1': 'yesterday', 0: 'today', 1: 'tomorrow' }, year: 'year', quarter: 'quarter', month: 'month', week: 'week', hour: { 0: 'this hour' }, minute: { 0: 'this minute' }, second: { 0: 'now' } };
class RelativeTimeFormat {
  constructor(locales, options) { this._loc = resolve(locales); this._o = Object.assign({ numeric: 'always', style: 'long', numberingSystem: 'latn' }, options); this._nf = new NumberFormat(this._loc); }
  formatToParts(v, unit) {
    const u = String(unit).replace(/s$/, '');
    if (!RT_SHORT[u]) throw new RangeError('Invalid unit argument for format() ' + unit);
    v = Number(v);
    if (this._o.numeric === 'auto') {
      const a = RT_AUTO[u];
      if (typeof a === 'object' && a[v] !== undefined) return [{ type: 'literal', value: a[v] }];
      if (typeof a === 'string' && (v === -1 || v === 0 || v === 1)) return [{ type: 'literal', value: (v < 0 ? 'last ' : v > 0 ? 'next ' : 'this ') + a }];
    }
    const abs = Math.abs(v), neg = v < 0 || Object.is(v, -0);
    const name = this._o.style === 'long' ? u + (abs === 1 ? '' : 's') : RT_SHORT[u] === 'day' ? (abs === 1 ? 'day' : 'days') : RT_SHORT[u];
    const num = this._nf.formatToParts(abs).map((p) => Object.assign(p, { unit: u }));
    return neg ? [...num, { type: 'literal', value: ' ' + name + ' ago' }] : [{ type: 'literal', value: 'in ' }, ...num, { type: 'literal', value: ' ' + name }];
  }
  format(v, unit) { return this.formatToParts(v, unit).map((p) => p.value).join(''); }
  resolvedOptions() { return Object.assign({ locale: this._loc }, this._o); }
}

// ------------------------------------------------------------------------- Locale, DisplayNames, Segmenter
const LIKELY = { en: 'Latn-US', ur: 'Arab-PK', hi: 'Deva-IN', de: 'Latn-DE', fr: 'Latn-FR', es: 'Latn-ES', it: 'Latn-IT', pt: 'Latn-BR', ru: 'Cyrl-RU', ja: 'Jpan-JP', zh: 'Hans-CN', ko: 'Kore-KR', ar: 'Arab-EG', tr: 'Latn-TR', nl: 'Latn-NL', pl: 'Latn-PL', sv: 'Latn-SE', fa: 'Arab-IR', bn: 'Beng-BD' };
class Locale {
  constructor(tag, opts) {
    const c = canonical(tag).split('-u-')[0];
    const p = c.split('-');
    this.language = (opts && opts.language) || p[0];
    this.script = (opts && opts.script) || p.find((x, i) => i && x.length === 4);
    this.region = (opts && opts.region) || p.find((x, i) => i && (x.length === 2 || /^\d{3}$/.test(x)));
    Object.assign(this, { calendar: opts && opts.calendar, hourCycle: opts && opts.hourCycle, numberingSystem: opts && opts.numberingSystem, caseFirst: opts && opts.caseFirst, numeric: !!(opts && opts.numeric) });
  }
  get baseName() { return [this.language, this.script, this.region].filter(Boolean).join('-'); }
  maximize() { const l = LIKELY[this.language]; if (!l) return new Locale(this.baseName); const [s, r] = l.split('-'); return new Locale([this.language, this.script || s, this.region || r].join('-')); }
  minimize() { return new Locale(this.language + (this.region && LIKELY[this.language] && !LIKELY[this.language].endsWith(this.region) ? '-' + this.region : '')); }
  toString() { return this.baseName; }
  getTextInfo() { return { direction: ['ar', 'ur', 'fa', 'he'].includes(this.language) ? 'rtl' : 'ltr' }; }
  getWeekInfo() { return { firstDay: this.region === 'US' ? 7 : 1, weekend: [6, 7], minimalDays: 1 }; }
}
const LANG_NAMES = { en: 'English', ur: 'Urdu', hi: 'Hindi', de: 'German', fr: 'French', es: 'Spanish', it: 'Italian', pt: 'Portuguese', ru: 'Russian', ja: 'Japanese', zh: 'Chinese', ko: 'Korean', ar: 'Arabic', tr: 'Turkish', nl: 'Dutch', pl: 'Polish', sv: 'Swedish', fa: 'Persian', bn: 'Bangla' };
const REGION_NAMES = { US: 'United States', GB: 'United Kingdom', PK: 'Pakistan', IN: 'India', DE: 'Germany', FR: 'France', ES: 'Spain', IT: 'Italy', BR: 'Brazil', RU: 'Russia', JP: 'Japan', CN: 'China', KR: 'South Korea', CA: 'Canada', AU: 'Australia', AE: 'United Arab Emirates', SA: 'Saudi Arabia' };
class DisplayNames {
  constructor(locales, options) { this._loc = resolve(locales); this._o = Object.assign({ style: 'long', fallback: 'code' }, options); }
  of(code) {
    const c = String(code), t = this._o.type;
    const v = t === 'language' ? (LANG_NAMES[c.split('-')[0]] && (c.includes('-') ? LANG_NAMES[c.split('-')[0]] + ' (' + (REGION_NAMES[c.split('-').pop().toUpperCase()] || c.split('-').pop()) + ')' : LANG_NAMES[c])) : t === 'region' ? REGION_NAMES[c.toUpperCase()] : t === 'currency' ? CURRENCY[c.toUpperCase()] && CURRENCY[c.toUpperCase()][1].replace(/^./, (x) => x.toUpperCase()) : undefined;
    return v || (this._o.fallback === 'none' ? undefined : c);
  }
  resolvedOptions() { return Object.assign({ locale: this._loc }, this._o); }
}
class Segmenter {
  constructor(locales, options) { this._loc = resolve(locales); this._g = (options && options.granularity) || 'grapheme'; }
  segment(input) {
    const s = String(input), g = this._g, out = [];
    const re = g === 'word' ? /[\p{L}\p{N}_']+|\s+|[^\p{L}\p{N}_'\s]/gu : g === 'sentence' ? /[^.!?]+(?:[.!?]+\s*|$)|[.!?]+\s*/g : /\P{M}\p{M}*|\p{M}+/gu;
    let m;
    while ((m = re.exec(s))) { if (!m[0]) { re.lastIndex++; continue; } const seg = { segment: m[0], index: m.index, input: s }; if (g === 'word') seg.isWordLike = /[\p{L}\p{N}]/u.test(m[0]); out.push(seg); }
    return { [Symbol.iterator]: () => out[Symbol.iterator](), containing: (i = 0) => out.find((x) => i >= x.index && i < x.index + x.segment.length) };
  }
  resolvedOptions() { return { locale: this._loc, granularity: this._g }; }
}

// ------------------------------------------------------------------------- export
// Constructors callable without `new` where the spec allows it (NumberFormat, DateTimeFormat, Collator).
function ctor(C, callable) {
  const f = callable ? function (l, o) { return new C(l, o); } : C;
  if (callable) { f.prototype = C.prototype; Object.defineProperty(C.prototype, 'constructor', { value: f, configurable: true, writable: true }); }
  f.supportedLocalesOf = supportedLocalesOf;
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: 'Intl.' + C.name, configurable: true });
  return f;
}
const Intl = {
  NumberFormat: ctor(NumberFormat, true), DateTimeFormat: ctor(DateTimeFormat, true), Collator: ctor(Collator, true),
  PluralRules: ctor(PluralRules), RelativeTimeFormat: ctor(RelativeTimeFormat), ListFormat: ctor(ListFormat),
  Locale, DisplayNames: ctor(DisplayNames), Segmenter: ctor(Segmenter),
  getCanonicalLocales,
  supportedValuesOf: (k) => ({ calendar: ['gregory'], currency: Object.keys(CURRENCY).sort(), numberingSystem: ['latn'], timeZone: Object.keys(ZONES).filter((z) => z.includes('/') && z.toLowerCase() !== z).sort(), unit: Object.keys(UNITS).sort(), collation: ['default'] }[k] || []),
};
Object.defineProperty(Intl, Symbol.toStringTag, { value: 'Intl', configurable: true });

const nf = new NumberFormat();
const dtfCache = new Map();
const dtf = (l, o, req, def) => {
  if (l === undefined && o === undefined) { const k = req + def; let f = dtfCache.get(k); if (!f) dtfCache.set(k, (f = new DateTimeFormat(undefined, undefined, req, def))); return f; }
  return new DateTimeFormat(l, o, req, def);
};
const dateMethod = (req, def) => function (l, o) { return Number.isNaN(+this) ? 'Invalid Date' : dtf(l, o, req, def).format(this); };
const methods = {
  toLocaleString: function (l, o) { return this instanceof Date ? dateMethod('any', 'all').call(this, l, o) : (l === undefined && o === undefined ? nf : new NumberFormat(l, o)).format(this); },
  toLocaleDateString: dateMethod('date', 'date'),
  toLocaleTimeString: dateMethod('time', 'time'),
};
return { Intl, methods };
