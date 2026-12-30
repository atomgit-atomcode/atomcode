// Run against verify-web-command.py's disposable, authenticated TUI session.
import assert from 'node:assert/strict'
import {chromium} from 'playwright'

const plainHTTP = process.env.DSH_TEST_PLAIN_HTTP === '1'
const url = new URL('http://'+(plainHTTP ? 'dsh.test' : '127.0.0.1')+':'+process.env.TEST_PORT)
url.search = new URLSearchParams({sync:'1',session:process.env.TEST_SESSION,token:process.env.TEST_TOKEN})
const browser = await chromium.launch({args:plainHTTP ? ['--no-proxy-server','--host-resolver-rules=MAP dsh.test 127.0.0.1'] : [],executablePath:process.env.DSH_BROWSER ||
  (process.platform === 'darwin' ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' : chromium.executablePath())})
try {
  const page = await browser.newPage()
  if (process.env.DSH_TEST_ROUTE_TIMINGS) {
    const start = Date.now()
    const paths = new WeakMap()
    page.on('request', request => {
      if (!request.url().endsWith('/plugins/dsh/browser/exchange')) return
      const path = request.postDataJSON()?.path?.split('?')[0]
      paths.set(request,path)
      console.log(Date.now()-start,'request',path)
    })
    for (const event of ['requestfinished','requestfailed']) page.on(event, request => {
      if (!paths.has(request)) return
      const {requestStart,responseStart,responseEnd} = request.timing()
      console.log(Date.now()-start,event,paths.get(request),{requestStart,responseStart,responseEnd})
    })
  }
  page.setDefaultTimeout(30000)
  if (process.env.DSH_TEST_BROWSER_DEBUG) {
    page.on('pageerror',error => console.error(error.message))
    page.on('console',msg => { if (msg.type() === 'error' || msg.text().startsWith('registration:')) console.error(msg.text().slice(0,600)) })
    await page.addInitScript(() => { if (window === window.top) addEventListener('message',({data}) => {
      if (data?.type === 'atomcode.dsh.card-ready') console.log('registration:',data.state,JSON.stringify(data.overlays),JSON.stringify(data.shortcuts))
    }) })
  }
  const warnings = []
  page.on('console', message => {
    if (message.text().startsWith('[dsh-pet]')) warnings.push(message.text())
  })
  await page.addInitScript(() => {
    if (window === window.top) {
      localStorage.setItem('atomcode.lang','en')
      localStorage.setItem('atomcode.onboarding.done','1')
    }
  })
  await page.goto(url.href)
  if (plainHTTP) assert.equal(await page.evaluate(()=>isSecureContext),false)
  async function decodedPet() {
    // Installation and model authorization replace the live runtime before media loads.
    await page.locator('iframe[title="pet"]').waitFor({state:'visible',timeout:90000})
    const view = page.frameLocator('iframe[title="pet"]')
    const video = view.locator('video[src^="blob:"]').first()
    try {
      await video.waitFor({state:'attached',timeout:30000})
    } catch (error) {
      console.error('WebUI iframe titles:',await page.locator('iframe').evaluateAll(nodes => nodes.map(node => node.title)))
      console.error('Pet messages:',warnings.slice(-8))
      console.error('Pet media and config:',await view.locator('body').evaluate(async () => {
        const media = Array.from(document.querySelectorAll('video'),el => [el.getAttribute('src'),el.error?.code])
        const response = await fetch('/dsh-pet-7340/config',{signal:AbortSignal.timeout(5000)})
        return {media,status:response.status}
      }).catch(error => String(error)))
      throw error
    }
    await video.evaluate(el => el.readyState >= 2 || new Promise((ok,fail) => {
      const timer = setTimeout(() => fail(Error('Timed out decoding pet animation')),15000)
      el.addEventListener('loadeddata',() => { clearTimeout(timer); ok() },{once:true})
      el.addEventListener('error',() => { clearTimeout(timer); fail(Error('Pet animation failed to load')) },{once:true})
    }))
    assert.ok(await video.evaluate(el => el.videoWidth > 0 && el.videoHeight > 0))
    assert.deepEqual(await view.locator('body').evaluate(() => {
      let parentReadable = true
      try { void parent.document } catch { parentReadable = false }
      return [self.origin, parentReadable]
    }), ['null', false])
    return view
  }
  async function changeModelAccess(enable) {
    await page.locator('.sidebar-settings-btn:visible, .rail-btn-settings:visible').first().click()
    await page.getByRole('button',{name:'DSH plugins',exact:true}).click()
    const row = page.locator('section').filter({has:page.getByText('dsh-pet',{exact:true})}).last()
    if (enable) {
      // DSH settings now use the full-page settings shell.
      const dialog = page.locator('.settings-shell.dsh-plugin-dialog')
      assert.equal(await dialog.evaluate(node => node.clientWidth), page.viewportSize().width)
      await page.getByLabel('npm package or pinned Git URL').fill('dsh-pet@0.4.14')
      await page.getByRole('button',{name:'Install',exact:true}).click()
      const trust = row.getByRole('button',{name:'Trust this version',exact:true})
      await trust.waitFor({timeout:120000})
      assert.equal(await row.getByRole('button',{name:'Allow model access',exact:true}).count(),0)
      await trust.click()
      await row.getByText('This plugin is waiting for model access. Grant access to enable the features that need it.').waitFor()
      assert.equal(await row.getByRole('button',{name:'Plugin settings',exact:true}).count(),0)
    } else {
      await row.getByText('Manage',{exact:true}).click()
    }
    const operation = enable ? 'allow-model' : 'deny-model'
    const change = page.waitForResponse(reply => reply.url().endsWith('/plugins/dsh') &&
      reply.request().method() === 'POST' && reply.request().postDataJSON()?.operation === operation)
    await row.getByRole('button',{name:enable ? 'Allow model access' : 'Revoke model access',exact:true}).click()
    const response = await change
    assert.equal(response.status(),204,await response.text())
    if (enable) {
      await row.getByRole('button',{name:'Plugin settings',exact:true}).click()
      const settings = row.locator('iframe.dsh-plugin-settings-frame')
      await settings.waitFor()
      assert.ok((await settings.boundingBox()).height > 150)
      const config = settings.contentFrame()
      await config.locator('.dsh-pet-cfg__tab.is-active').first().waitFor()
      const displayHelp = config.locator('.dsh-pet-cfg__q[data-tip*="desktop"][data-tip*="both"]').first()
      await displayHelp.hover()
      const tip = config.getByRole('tooltip').filter({hasText:'desktop'})
      await tip.waitFor()
      const [background, text, opacity] = await tip.evaluate(async node => {
        await Promise.all(node.getAnimations().map(animation => animation.finished))
        const style = getComputedStyle(node)
        return [style.backgroundColor, style.color, style.opacity]
      })
      assert.equal(opacity, '1', 'the tooltip must be fully visible after fading in')
      assert.match(background, /^rgb\(/, 'the tooltip must cover the form values behind it')
      assert.notEqual(text, background)
    } else await row.getByRole('button',{name:'Allow model access',exact:true}).waitFor()
    await page.locator('.modal-close:visible').last().click()
  }
  await changeModelAccess(true)
  const pet = await decodedPet()
  const hit = pet.locator('.dsh-pet-hit').first()
  const hitBox = await hit.boundingBox()
  assert.ok(hitBox)
  await page.mouse.move(hitBox.x+hitBox.width/2,hitBox.y+hitBox.height/2)
  await page.mouse.down()
  try {
    await pet.locator('.dsh-pet-hit.dragging').first().waitFor()
    await page.mouse.move(hitBox.x+hitBox.width/2-85,hitBox.y+hitBox.height/2-40,{steps:12})
    assert.ok((await hit.boundingBox()).x < hitBox.x-15)
  } finally { await page.mouse.up(); }
  await page.locator('.message-input').press(await page.evaluate(() => /^Mac/.test(navigator.platform)) ? 'Meta+Shift+p' : 'Control+Shift+p')
  const panel = page.frameLocator('iframe[title="Pet chat"]')
  const composer = panel.getByRole('textbox')
  await panel.getByText('No conversations yet',{exact:true}).waitFor()
  await composer.fill('native-model-probe')
  await panel.getByRole('button',{name:'Send',exact:true}).click()
  try { await panel.getByText('Native model fixture reply',{exact:true}).waitFor() }
  catch (error) { console.error('Pet chat panel:',await panel.locator('body').innerText()); throw error }
  await page.getByRole('button',{name:'Close workspace panel'}).click()
  const input = page.locator('.message-input')
  await input.fill('/pet')
  await page.locator('.slash-row').filter({hasText:'/pet'}).first().click()
  await input.press('Enter')
  const option = pet.getByRole('option').first()
  await option.waitFor()
  const executed = page.waitForResponse(reply => reply.url().endsWith('/plugins/dsh/browser/command') &&
    reply.request().postDataJSON()?.action?.method === 'execute')
  await option.click()
  const response = await executed
  assert.equal(response.status(),200)
  const receipt = await response.json()
  assert.ok(receipt.commandId)
  assert.equal(receipt.result.kind,'success',JSON.stringify(receipt.result))
  assert.match(receipt.result.text,/已选择桌宠/u)
  await option.waitFor({state:'detached'})
  await page.reload()
  await decodedPet()
  const {generation,modules:entries} = await page.evaluate(async session => (await fetch('/plugins/dsh/browser?session='+encodeURIComponent(session))).json(),process.env.TEST_SESSION)
  const digest = entries.find(entry => entry.name === 'dsh-pet').digest
  await changeModelAccess(false)
  const retired = await page.evaluate(async body => (await fetch('/plugins/dsh/browser/exchange',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)})).status,
    {generation,digest,session:process.env.TEST_SESSION,packageName:'dsh-pet',method:'GET',path:'/dsh-pet-7340/config',headers:[]})
  assert.equal(retired,409)
  console.log('Published pet decoded its animation, executed a picker selection and reloaded in the authenticated WebUI.')
} finally { await browser.close() }
