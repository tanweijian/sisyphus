import { http, HttpResponse, delay } from 'msw'
import { jsonError } from '../policy'
import { overviewSnapshot } from '../fixtures/overview'
import { allDynamicSummaries } from '../engine'

export function createOverviewHandlers(guard: (request: Request) => ReturnType<typeof jsonError> | null) {
  return {
    overview: http.get('/api/v1/overview', async ({ request }) => {
      const denied = guard(request)
      if (denied != null) return denied
      await delay(200)
      if (new URL(request.url).searchParams.get('_mock_error') === '1') {
        return jsonError(500, 'INTERNAL', '服务内部错误（mock 错误态演示）')
      }
      // 契约票 #104（W4）：快照合并动态构建（最近构建可见排队/运行中动态态，
      // 队列深度同口径）——触发成功后前端刷新快照即见新构建（W2 闭环）。
      return HttpResponse.json(overviewSnapshot(allDynamicSummaries()))
    }),

  }
}
