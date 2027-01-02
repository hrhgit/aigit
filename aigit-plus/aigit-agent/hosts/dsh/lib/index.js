// DSH 只在进程内通知插件。用 --patch 加载这个模块，转交原生字段，
// 让 Go 适配器判断事件和回答。session/event 和 session/disposed 是同步通知。
import { spawnSync } from 'node:child_process'
import { randomBytes, randomUUID } from 'node:crypto'
import { createServer } from 'node:net'

export const name = 'aigit-agent'
export const inject = ['agents', 'tools', 'sessions']

function message(text) {
  return { id: randomUUID(), role: 'user', source: { kind: name }, content: [{ type: 'text', text }] }
}

// listen 开一个只听本机的端口，让底座能叫醒闲着的会话。口令每个进程一份，随通知报给底座。
function listen(ctx) {
  const token = randomBytes(32).toString('hex')
  const wake = {}

  function take(line) {
    const { token: given, session, text } = JSON.parse(line)
    if (given !== token) return 'token'
    const agent = ctx.get('agents')?.get(session)
    if (!agent) return 'no_session'
    if (agent.status !== 'idle') return 'busy'
    agent.followup(message(text))
  }

  const server = createServer(socket => {
    let got = ''
    socket.setEncoding('utf8')
    socket.setTimeout(5000, () => socket.destroy())
    socket.on('error', () => {})
    socket.on('data', part => {
      got += part
      const end = got.indexOf('\n')
      if (end < 0) return
      let why
      try { why = take(got.slice(0, end)) } catch (err) { why = String(err) }
      got = ''
      socket.end(JSON.stringify(why ? { ok: false, why } : { ok: true }) + '\n')
    })
  })
  // 开不了端口只是叫不醒，别的照常。
  server.on('error', () => {})
  server.listen(0, '127.0.0.1', () => { wake.at = { port: server.address().port, token } })
  server.unref()
  ctx.effect?.(() => () => server.close())
  return wake
}

export function apply(ctx, config = {}) {
  const wake = listen(ctx)
  const roots = new Map()
  // dsh 对被拦下的调用也通知 post。只转交我们报过开始的那次执行。
  const running = new WeakSet()
  const continued = new WeakMap()
  const stopped = new WeakMap()

  function send(session, hook, fields = {}) {
    const cwd = ctx.get('workingDirectory')?.get(session) ?? session.header.cwd
    const parent = session.header.origin === 'subagent' ? session.header.parentSession : undefined
    const root = roots.get(parent) ?? parent ?? session.id
    if (hook === 'agent/created') roots.set(session.id, root)
    const input = JSON.stringify({ hook, session: session.id, root, cwd, pid: process.pid, wake: wake.at, ...fields })
    const run = spawnSync(config.executable ?? 'aigit-agent-hook', ['dsh'], { cwd, input, encoding: 'utf8' })
    return run.status === 0 && run.stdout ? JSON.parse(run.stdout) : {}
  }

  ctx.on('agent/created', ({ agent, source }) => {
    const { text } = send(agent.session, 'agent/created', { source })
    if (text) agent.inject(message(text))
  })

  ctx.on('agent/pre-step', async (step, next) => {
    const decision = await next()
    if (decision.kind !== 'enter') return decision
    const { agent, turn, messages } = step
    const { text } = send(agent.session, 'agent/pre-step', {
      turn, step: step.step, messages: step.step === 1 ? messages : undefined,
    })
    if (!text) return decision
    return { ...decision, messages: [...decision.messages, message(text)] }
  })

  ctx.on('tools/pre-execute', async (exec, next) => {
    const decision = await next()
    if (!exec.agent || decision?.kind === 'deny' || decision?.kind === 'block') return decision
    const { deny, text } = send(exec.agent.session, 'tools/pre-execute', {
      callId: exec.callId, name: exec.name, args: exec.arguments,
    })
    if (deny) return { kind: 'deny', reason: deny }
    running.add(exec)
    if (text) exec.agent.inject(message(text))
    return decision
  })

  ctx.on('tools/post-execute', async (exec, result, next) => {
    const decision = await next()
    if (!running.delete(exec)) return decision
    const { text } = send(exec.agent.session, 'tools/post-execute', {
      callId: exec.callId, name: exec.name, args: exec.arguments, result,
    })
    if (!text) return decision
    const additionalContexts = [...(decision?.additionalContexts ?? []), message(text)]
    return { kind: 'accept', ...decision, additionalContexts }
  })

  ctx.on('agent/turn-stopping', ({ agent, turn }) => {
    const { session } = agent
    const reply = send(session, 'agent/turn-stopping', { turn, again: continued.get(session) === turn })
    if (reply.continue) {
      continued.set(session, turn)
      agent.steer(message(reply.continue))
    } else {
      stopped.set(session, turn)
    }
  })

  ctx.on('session/event', (session, { type, data }) => {
    if (type === 'turn/end' && stopped.get(session) !== data.turn) {
      send(session, type, { data })
    } else if (type === 'compaction/end' && !data.error && roots.get(session.id) === session.id) {
      send(session, type, { turn: data.turn })
    } else if (type === 'approval/asked' || type === 'job/settled') {
      send(session, type, { data: type === 'approval/asked' ? { toolName: data.toolName } : data })
    }
  })

  ctx.on('session/disposed', session => {
    if (roots.get(session.id) === session.id) send(session, 'session/disposed')
    roots.delete(session.id)
  })
}
