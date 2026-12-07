// A trusted module with no slots starts with an empty shortcut catalog.
import assert from 'node:assert/strict'
import {chromium} from 'playwright'

const plainHTTP = process.env.DSH_TEST_PLAIN_HTTP === '1'
const url = new URL('http://'+(plainHTTP ? 'dsh.test' : '127.0.0.1')+':'+process.env.TEST_PORT)
url.search = new URLSearchParams({sync:'1',session:process.env.TEST_SESSION,token:process.env.TEST_TOKEN})
const browser = await chromium.launch({args:plainHTTP ? ['--no-proxy-server','--host-resolver-rules=MAP dsh.test 127.0.0.1'] : [],executablePath:process.env.DSH_BROWSER ||
  (process.platform === 'darwin' ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' : chromium.executablePath())})
try {
  const context = await browser.newContext()
  const page = await context.newPage()
  await page.addInitScript(() => {
    if (window !== window.top) return
    localStorage.setItem('atomcode.onboarding.done','1')
    localStorage.setItem('atomcode.lang','en')
    addEventListener('message',({data}) => {
      if (data?.type === 'atomcode.dsh.card-ready' && data.state === 'active' && data.shortcuts.length === 0)
        requestAnimationFrame(() => { window.emptyCatalogReady = true })
    })
    addEventListener('keydown',event => {
      queueMicrotask(() => { if (event.code === 'Slash') window.shortcutConsumed = event.defaultPrevented })
    })
  })
  await page.goto(url.href)
  if (plainHTTP) assert.deepEqual(await page.evaluate(()=>[isSecureContext,typeof crypto.randomUUID,typeof crypto.subtle]),[false,'undefined','undefined'])
  const input = page.locator('.message-input')
  const key = await page.evaluate(() => /mac|ipad|iphone/i.test(navigator.platform) ? 'Meta+/' : 'Control+/')
  let receipt
  for (let i=0;i<2;i++) {
    if (i) await page.reload()
    await page.waitForFunction(() => window.emptyCatalogReady)
    const body = page.frameLocator('iframe[hidden]').locator('body[data-clock-runs]')
    await body.waitFor({state:'attached'})
    await body.evaluate(() => window.dispatchEvent(new Event('clock-enable')))
    // MessagePort delivery is asynchronous. Probe until the owner's first
    // dispatch arrives, allowing for an event still queued after registration.
    const activeKey = i ? key.split('+')[0]+'+Shift+j' : key
    let ran = false
    for (let n=0;n<20 && !ran;n++) {
      await input.press(activeKey)
      ran = Number(await body.getAttribute('data-clock-runs')) > 0
    }
    assert.ok(ran,'the late registration should receive a host key')
    if (i === 0) {
      await body.evaluate(() => window.dispatchEvent(new Event('clock-reserve')))
      const beforeReservation = await body.getAttribute('data-clock-runs')
      await input.press(key)
      assert.equal(await page.evaluate(() => window.shortcutConsumed),false)
      assert.equal(await body.getAttribute('data-clock-runs'),beforeReservation)
      await body.evaluate(() => window.dispatchEvent(new Event('clock-release')))
      // A fixed-catalog change crosses the port after the plugin call returns.
      let resumed = false
      for (let n=0;n<20 && !resumed;n++) {
        await input.press(key)
        resumed = Number(await body.getAttribute('data-clock-runs')) > Number(beforeReservation)
      }
      assert.ok(resumed,'releasing the fixed binding must restore the command')
      await page.evaluate(() => {
        const host = document.createElement('div')
        document.body.append(host)
        const root = host.attachShadow({mode:'open'})
        root.innerHTML = '<div contenteditable aria-label="Shadow editor"></div><div class="xterm"><textarea aria-label="Terminal input"></textarea></div><input type="password" aria-label="Password">'
      })
      await page.getByLabel('Terminal input').press(key)
      await page.frameLocator('iframe[hidden]').locator('body[data-clock-region="terminal"]').waitFor({state:'attached'})
      await page.getByLabel('Shadow editor').press(key)
      await page.frameLocator('iframe[hidden]').locator('body[data-clock-region="editable"]').waitFor({state:'attached'})
      await page.getByLabel('Password').press(key)
      assert.equal(await page.evaluate(() => window.shortcutConsumed),false)
      await input.dispatchEvent('compositionstart')
      await input.press(key)
      assert.equal(await page.evaluate(() => window.shortcutConsumed),false)
      await input.dispatchEvent('compositionend')
      await body.evaluate(() => window.dispatchEvent(new Event('clock-rebind')))
      await page.frameLocator('iframe[hidden]').locator('body[data-clock-save="saved"]').waitFor({state:'attached'})
      const peer = await page.context().newPage()
      try {
        await peer.goto(url.href)
        const peerFrame = peer.frameLocator('iframe[hidden]')
        const peerBody = peerFrame.locator('body[data-clock-runs]')
        await peerBody.evaluate(() => window.dispatchEvent(new Event('clock-enable')))
        for (let n=0;n<20 && !Number(await peerBody.getAttribute('data-clock-runs'));n++)
          await peer.locator('.message-input').press(key.split('+')[0]+'+Shift+j')
        assert.ok(Number(await peerBody.getAttribute('data-clock-runs'))>0)
        await peerBody.evaluate(() => window.dispatchEvent(new CustomEvent('clock-rebind',{detail:'reset'})))
        await peerFrame.locator('body[data-clock-save="saved"]').waitFor({state:'attached'})
        const before = Number(await body.getAttribute('data-clock-runs'))
        for (let n=0;n<20 && Number(await body.getAttribute('data-clock-runs'))===before;n++) await input.press(key)
        assert.ok(Number(await body.getAttribute('data-clock-runs'))>before,'a reset in a peer tab updates the live catalog')
        await body.evaluate(() => window.dispatchEvent(new Event('clock-rebind')))
        await page.frameLocator('iframe[hidden]').locator('body[data-clock-save="saved"]').waitFor({state:'attached'})
      } finally { await peer.close() }
      await body.evaluate(() => window.dispatchEvent(new Event('clock-disable')))
      const before = await body.getAttribute('data-clock-runs')
      await input.press(key)
      assert.equal(await page.evaluate(() => window.shortcutConsumed),false)
      assert.equal(await body.getAttribute('data-clock-runs'),before)
      await body.evaluate(() => window.dispatchEvent(new Event('clock-sequence')))
      const prefix = key.split('+')[0]+'+Shift+'
      await input.focus()
      // Wait for asynchronous observer enrollment before exercising the sequence.
      for (let i=0;i<20 && !(await body.getAttribute('data-clock-sequence'));i++) await input.press(prefix+'k')
      assert.ok(await body.getAttribute('data-clock-sequence'))
      await input.press('x')
      await page.keyboard.down(key.split('+')[0])
      await page.keyboard.down('Shift')
      try {
        await page.keyboard.press('KeyK')
        await page.keyboard.press('KeyL')
      } finally {
        await page.keyboard.up('Shift')
        await page.keyboard.up(key.split('+')[0])
      }
      await page.frameLocator('iframe[hidden]').locator(`body[data-clock-sequence$='"reset","KeyK","KeyL"]']`).waitFor({state:'attached'})
      assert.ok(!JSON.parse(await body.getAttribute('data-clock-sequence')).includes('KeyX'))
      await body.evaluate(() => window.dispatchEvent(new Event('clock-sequence-off')))
      const sent = page.waitForResponse(r => r.url().endsWith('/live/message') && r.request().method() === 'POST')
      await input.fill('hold-command-test')
      await input.press('Enter')
      receipt = await (await sent).json()
      assert.equal(receipt.accepted,true)
      assert.ok(receipt.binding_id)
    } else {
      const beforeOldKey = await body.getAttribute('data-clock-runs')
      await input.press(key)
      assert.equal(await page.evaluate(() => window.shortcutConsumed),false)
      assert.equal(await body.getAttribute('data-clock-runs'),beforeOldKey)
      console.log('A routed plugin saved its Web shortcut and recovered the edited binding after a full page reload.')
      // This page instance has no submit receipt. It must discover the turn
      // from the owner after replay, using the package's published reference.
      const lookup = page.waitForResponse(r => new URL(r.url()).pathname === '/live/stop-turn' && r.request().method() === 'GET')
      await body.evaluate(() => window.dispatchEvent(new Event('clock-enable-stop')))
      const observed = await lookup
      assert.equal(observed.headers()['cache-control'],'no-store')
      const other = new URL(observed.url())
      other.searchParams.set('session_id', 'different-session')
      const refused = await page.evaluate(async href => (await fetch(href)).status,other.href)
      assert.equal(refused,409)
      const target = await observed.json()
      assert.deepEqual(target,{binding_id:receipt.binding_id,generation:receipt.generation,turn_id:receipt.turn_id})
      await page.locator('.btn-stop').waitFor()
      await input.focus()
      const requests = []
      page.on('request',r => { if (r.url().endsWith('/live/stop-turn') && r.method() === 'POST') requests.push(r.postDataJSON()) })
      await input.press('Escape')
      assert.deepEqual(requests,[])
      const stopped = page.waitForResponse(r => r.url().endsWith('/live/stop-turn') && r.request().method() === 'POST')
      await input.press('Escape')
      assert.equal((await (await stopped).json()).accepted,true)
      assert.deepEqual(requests,[{session_id:process.env.TEST_SESSION,...target}])
      await page.locator('.btn-stop').waitFor({state:'hidden'})
      console.log('After reloading a running session, double Escape stopped the turn identified by its original submit receipt.')
      await page.locator('.sidebar-settings-btn:visible, .rail-btn-settings:visible').first().click()
      await page.getByRole('button',{name:'DSH plugins',exact:true}).click()
      await page.getByText('Manage',{exact:true}).click()
      await page.getByRole('button',{name:'Revoke trust',exact:true}).click()
      await page.getByRole('button',{name:'Trust this version',exact:true}).waitFor()
      await page.locator('.modal-close:visible').last().click()
      await body.waitFor({state:'detached'})
      await input.press(key)
      assert.equal(await page.evaluate(() => window.shortcutConsumed),false)
    }
  }
  console.log('Shortcut-only package registered after activation, handled the composer key, disposed it, reloaded and released its binding on trust revocation.')
} finally { await browser.close() }
