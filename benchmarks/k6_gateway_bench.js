import http from 'k6/http';
import { check } from 'k6';

const BASE_URL = __ENV.TARGET_URL || 'http://127.0.0.1:8080';
const MODE = __ENV.BENCH_MODE || 'cached'; // 'cached' or 'proxy'

export const options = {
  scenarios: {
    steady_burst: {
      executor: 'constant-vus',
      vus: Number(__ENV.VUS || 40),
      duration: __ENV.DURATION || '12s',
    },
  },
  thresholds: {
    http_req_failed: ['rate<0.01'],
  },
};

export default function () {
  const idx = (__VU * 100000 + __ITER) % 10;
  const promptText =
    MODE === 'cached'
      ? `Check Infosys company website validity batch ${idx}`
      : `Unique uncached prompt vu=${__VU} iter=${__ITER} check attendance`;

  const headers = {
    'Content-Type': 'application/json',
    'Authorization': 'Bearer k6-bench-key',
  };
  if (MODE === 'proxy') {
    headers['Cache-Control'] = 'no-cache';
  }

  const payload = JSON.stringify({
    model: 'meiyon-auto',
    messages: [{ role: 'user', content: promptText }],
    temperature: 0.2,
  });

  const res = http.post(`${BASE_URL}/v1/chat/completions`, payload, { headers });
  check(res, {
    'status is 200': (r) => r.status === 200,
    'has assistant message': (r) => r.body && r.body.includes('choices'),
  });
}
