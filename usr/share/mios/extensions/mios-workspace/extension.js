const vscode = require('vscode')
const fs = require('node:fs')
const path = require('node:path')
const {window, workspace, commands} = vscode
const run = command => commands.executeCommand(command)

function catalogHeads() {
  const names = []
  const files = [
    process.env.MIOS_TOML,
    process.env.MIOS_TOML_ROOT ? path.join(process.env.MIOS_TOML_ROOT, 'usr/share/mios/mios.toml') : '',
    '/usr/share/mios/mios.toml',
    '/etc/mios/mios.toml',
    path.join(process.env.HOME || '', '.config/mios/mios.toml'),
  ].filter(Boolean)
  for (const file of files) {
    try {
      const text = fs.readFileSync(file, 'utf8')
      const start = text.indexOf('[agent_cli]')
      if (start < 0) continue
      const rest = text.slice(start)
      const toolsAt = rest.indexOf('tools = [')
      if (toolsAt < 0) continue
      let i = toolsAt + 'tools = ['.length
      let depth = 1
      let body = ''
      for (; i < rest.length && depth; i++) {
        const ch = rest[i]
        if (ch === '[') depth++
        else if (ch === ']') depth--
        if (depth) body += ch
      }
      for (const match of body.matchAll(/\{\s*name = "([a-z][a-z0-9-]*)"/g))
        names.push(match[1])
      if (names.length) break
    } catch (_) {}
  }
  return [...new Set(names)]
}

function workspaceRoot() {
  const folders = workspace.workspaceFolders || []
  const file = workspace.workspaceFile
  if (file && file.scheme === 'file' && path.basename(file.fsPath) === 'mios.code-workspace') {
    const dir = path.dirname(file.fsPath)
    return folders.find(f => path.dirname(f.uri.fsPath) === dir) || folders[0]
  }
  return folders.find(f => fs.existsSync(path.join(f.uri.fsPath, 'mios.code-workspace')))
    || folders.find(f => path.basename(f.uri.fsPath) === 'MiOS')
    || folders[0]
}

exports.activate = context => {
  const root = workspaceRoot()
  if (!root) return
  run('setContext', 'mios.workspaceReady', true)
  const keys = new Map(context.extension.packageJSON.contributes.keybindings.map(b =>
    [b.command, b.key.split('+').map(k => k[0].toUpperCase() + k.slice(1)).join('+')]))
  let home
  const terminal = async (fresh = false, text) => {
    const existing = window.terminals.find(t => t.name === 'MiOS TmuxOS')
    const nativePath = '/usr/libexec/mios/mios-terminal'
    const native = fs.existsSync('/usr/libexec/mios/mios-tmux') && fs.existsSync(nativePath)
    const term = (!fresh && existing && !text) || window.createTerminal({
      name: native ? 'MiOS TmuxOS' : 'MiOS recovery shell',
      shellPath: native ? nativePath : '/bin/bash', shellArgs: native ? ['--action','terminal'] : ['-l'],
      env: {TMUX:null, TMUX_PANE:null, MIOS_TERMINAL_DIRECTORY:root.uri.fsPath},
      cwd:root.uri, location:vscode.TerminalLocation.Panel
    })
    if (!native) window.showWarningMessage('MiOS tmux is unavailable. Opened a recovery shell.')
    await run('workbench.view.explorer')
    await run('workbench.action.closePanel')
    term.show()
    if (text) term.sendText(text, true)
  }
  const launchHead = name => terminal(true, 'mios agent ' + name)
  const actions = new Map([
    ['terminal',()=>terminal()],['new',()=>terminal(true)],
    ['files',()=>run('workbench.view.explorer')],['search',()=>run('workbench.action.findInFiles')],
    ['git',()=>run('workbench.view.scm')],['tasks',()=>window.showTextDocument(vscode.Uri.joinPath(root.uri,'TASKS.md'))]
  ])
  const start = async () => {
    await run('workbench.action.closePanel')
    if (home) return home.reveal()
    home = window.createWebviewPanel('mios.start','MiOS Home',vscode.ViewColumn.Active,{enableScripts:true,localResourceRoots:[]})
    home.onDidDispose(()=>{home=undefined})
    home.webview.onDidReceiveMessage(key=>{
      if (typeof key === 'string' && key.startsWith('head:')) return launchHead(key.slice(5))
      actions.get(key)?.()
    })
    const nonce = require('node:crypto').randomBytes(18).toString('base64')
    const heads = catalogHeads().map(name =>
      `<button data-id="head:${name}">${name}<kbd>head</kbd></button>`).join('')
    home.webview.html = fs.readFileSync(context.asAbsolutePath('home.html'),'utf8').replaceAll('NONCE',nonce)
      .replace(/KEY:(mios\.\w+)/g, (_, id) => keys.get(id)?.replace(/[^a-z0-9+ -]/gi,'') || '')
      .replace('HEADS', heads)
  }
  for (const [id,fn] of [['mios.home',start],['mios.terminal',()=>terminal()],['mios.newTerminal',()=>terminal(true)]])
    context.subscriptions.push(commands.registerCommand(id,fn))
  const item = window.createStatusBarItem(vscode.StatusBarAlignment.Left,1000)
  item.text = '$(home) MiOS'
  item.command = 'mios.home'
  item.tooltip = 'MiOS Home · ' + (keys.get('mios.home') || '')
  context.subscriptions.push(item)
  item.show()
  const startInTerminal = workspace.getConfiguration('mios').get('startInTerminal')
  return startInTerminal === true ? terminal() : start()
}

exports.catalogHeads = catalogHeads
