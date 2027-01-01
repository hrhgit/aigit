// 每个规则文件开始之前先跑这一段，备好能用的函数。$ 是底座给的，跑完就收走。
(function (global, $) {
  'use strict'
  const answers = {
    text: text => ({ text: String(text) }),
    deny: deny => ({ deny: String(deny) }),
    cont: text => ({ continue: String(text) }),
    rewrite: (rewrite, options) => ({ rewrite, ...(options?.orDeny ? { or_deny: true } : {}) }),
    keep: () => ({ keep: true }),
    drop: why => ({ drop: String(why ?? '不用了') }),
  }
  const op = (name, args) => $.op(name, JSON.stringify(args ?? {})).then(JSON.parse)
  const box = of => ({
    get: key => { const v = $.get(of, String(key)); return v === undefined ? undefined : JSON.parse(v) },
    set: (key, value) => $.set(of, String(key), value === undefined ? 'null' : JSON.stringify(value)),
  })
  const show = value => typeof value === 'string' ? value : value instanceof Error ? String(value) : JSON.stringify(value)
  const state = session => {
    if (typeof session !== 'string' || !session) throw new TypeError('state 要写会话地址，例如 state(e.session)')
    return box(session)
  }
  state.repo = box('')
  const log = (...values) => $.log(values.map(show).join(' '))
  const all = {
    ...answers, state, log, console: { log },
    config: key => $.config(String(key)),
    say: (to, text, options) => op('say', { from: $.name, ...options, to, text }),
    run: (program, ...args) => {
      const options = args.length && typeof args.at(-1) === 'object' ? args.pop() : {}
      return $.run(JSON.stringify({ ...options, command: [program, ...args].map(String) })).then(JSON.parse)
    },
  }
  for (const name of $.ops) all[name] ??= args => op(name, args)
  for (const name in all) Object.defineProperty(global, name, { value: all[name] })
  // 下面两个给底座用：出错时造一个带代码的错误，把返回的东西整理成回答。
  return {
    error: (code, text) => Object.assign(new Error(text), { code }),
    answer: value => {
      if (Array.isArray(value)) value = Object.assign({}, ...value)
      return value === undefined || value === null ? '' : JSON.stringify(value) ?? ''
    },
  }
})
