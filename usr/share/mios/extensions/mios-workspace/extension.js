const vscode = require('vscode')
const fs = require('node:fs')
const {window, workspace, commands} = vscode
const run = command => commands.executeCommand(command)
exports.activate = context => {
  const root = workspace.workspaceFolders?.find(f => fs.existsSync(f.uri.fsPath + '/mios.code-workspace'))
  if (!root || !workspace.isTrusted) return
  run('setContext', 'mios.workspaceReady', true)
  const keys = new Map(context.extension.packageJSON.contributes.keybindings.map(b =>
    [b.command, b.key.split('+').map(k => k[0].toUpperCase() + k.slice(1)).join('+')]))
  let home
  const terminal = async (fresh = false) => {
    const existing = window.terminals.find(t => t.name === 'MiOS Workspace Shell')
    const path = '/usr/libexec/mios/mios-terminal'
    const native = fs.existsSync('/usr/libexec/mios/mios-tmux') && fs.existsSync(path)
    const term = (!fresh && existing) || window.createTerminal({
      name: native ? 'MiOS Workspace Shell' : 'MiOS recovery shell',
      shellPath: native ? path : '/bin/bash', shellArgs: native ? ['--bare'] : ['-l'],
      env: {TMUX:null, TMUX_PANE:null, MIOS_TERMINAL_DIRECTORY:root.uri.fsPath},
      cwd:root.uri, location:vscode.TerminalLocation.Panel
    })
    if (!native) window.showWarningMessage('MiOS tmux is unavailable. Opened a recovery shell.')
    await run('workbench.view.explorer')
    // Reopen even a restored short panel so opensMaximized applies.
    await run('workbench.action.closePanel')
    term.show()
  }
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
    home.webview.onDidReceiveMessage(key=>actions.get(key)?.())
    const nonce = require('node:crypto').randomBytes(18).toString('base64')
    home.webview.html = fs.readFileSync(context.asAbsolutePath('home.html'),'utf8').replaceAll('NONCE',nonce)
      .replace(/KEY:(mios\.\w+)/g, (_, id) => keys.get(id)?.replace(/[^a-z0-9+ -]/gi,'') || '')
  }
  for (const [id,fn] of [['mios.home',start],['mios.terminal',()=>terminal()],['mios.newTerminal',()=>terminal(true)]])
    context.subscriptions.push(commands.registerCommand(id,fn))
  const item = window.createStatusBarItem(vscode.StatusBarAlignment.Left,1000)
  item.text = '$(home) MiOS'
  item.command = 'mios.home'
  item.tooltip = 'MiOS Home · ' + (keys.get('mios.home') || '')
  context.subscriptions.push(item)
  item.show()
  return workspace.getConfiguration('mios').get('startInTerminal') ? terminal() : start()
}
