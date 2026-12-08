// Run with DSH_TEST_SESSION_IMAGE=1 and verify-web-command.py's disposable session.
import assert from 'node:assert/strict'
import {chromium} from 'playwright'

const plainHTTP = process.env.DSH_TEST_PLAIN_HTTP === '1'
const url = new URL('http://'+(plainHTTP ? 'dsh.test' : '127.0.0.1')+':'+process.env.TEST_PORT)
url.search = new URLSearchParams({sync:'1',session:process.env.TEST_SESSION,token:process.env.TEST_TOKEN})
const browser = await chromium.launch({args:plainHTTP ? ['--no-proxy-server','--host-resolver-rules=MAP dsh.test 127.0.0.1'] : [],executablePath:process.env.DSH_BROWSER ||
  (process.platform === 'darwin' ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' : chromium.executablePath())})
const page = await browser.newPage({deviceScaleFactor:2})
try {
  await page.addInitScript(() => {
    if (window === window.top) {
      localStorage.setItem('atomcode.lang','en')
      localStorage.setItem('atomcode.onboarding.done','1')
    }
  })
  await page.goto(url.href)
  const pixel = page.frameLocator('iframe[title="Clock overlay"]').locator('img[data-clock-pixel][src^="blob:"]')
  await pixel.waitFor({state:'attached'})
  if (plainHTTP) assert.deepEqual(await pixel.evaluate(()=>[isSecureContext,typeof crypto.subtle]),[false,'undefined'])
  assert.deepEqual(await pixel.evaluate(async img => {
    await img.decode()
    return [img.naturalWidth,img.naturalHeight,img.dataset.loadError]
  }),[1,1,undefined])
  const swaps = await pixel.evaluate(async img => {
    const prior = img.src
    const revoke = URL.revokeObjectURL
    const revoked = []
    URL.revokeObjectURL = url => { revoked.push(url); revoke.call(URL,url) }
    img.src = './clock/pixel.png?revision=2'
    const ready = new Promise((resolve,reject) => {
      img.addEventListener('load',resolve,{once:true})
      img.addEventListener('error',reject,{once:true})
    })
    await ready
    URL.revokeObjectURL = revoke
    return [img.naturalWidth,img.src !== prior,revoked.includes(prior)]
  })
  assert.deepEqual(swaps,[1,true,true])
  const responsive = await pixel.evaluate(async anchor => {
    const picture = document.createElement('picture')
    const source = document.createElement('source')
    // Keep the embedded comma in this data URL intact. The relative candidate matches both standard and high-density screens.
    const embedded = 'data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22/%3E'
    source.srcset = embedded + ' 0.5x, ./clock/pixel.png?picture 1x'
    const img = new Image()
    picture.append(source,img)
    anchor.after(picture)
    async function selected(owner) {
      for (let i=0; i<100; i++) {
        if (img.complete && img.currentSrc.startsWith('blob:') && owner.srcset.includes(img.currentSrc)) {
          await img.decode()
          return img.currentSrc
        }
        await new Promise(resolve => setTimeout(resolve,50))
      }
      throw Error('Responsive plugin image did not decode: '+JSON.stringify({density:devicePixelRatio,connected:img.isConnected,candidates:owner.srcset,selected:img.currentSrc,width:img.naturalWidth,complete:img.complete}))
    }
    const first = await selected(source)
    const retained = source.srcset.includes(embedded+' 0.5x')
    img.srcset = './clock/pixel.png?one 1x, ./clock/pixel.png?two 2x'
    source.remove()
    const second = await selected(img)
    const selectedDescriptor = img.srcset.split(', ').find(candidate => candidate.startsWith(second+' '))?.split(' ')[1]
    picture.remove()
    return {density:devicePixelRatio,retained,replaced:first !== second,selectedDescriptor}
  })
  assert.ok(responsive.retained && responsive.replaced)
  assert.equal(responsive.selectedDescriptor,responsive.density > 1 ? '2x' : '1x')
  const duration = await pixel.evaluate(async anchor => {
    const audio = document.createElement('audio')
    audio.preload = 'metadata'
    const source = document.createElement('source')
    source.src = 'clock/tone.wav'
    source.type = 'audio/wav'
    audio.append(source)
    anchor.after(audio)
    try {
      for (let i=0; i<100; i++) {
        if (audio.currentSrc.startsWith('blob:') && Number.isFinite(audio.duration)) return audio.duration
        await new Promise(resolve => setTimeout(resolve,50))
      }
      throw Error('Plugin audio source metadata unavailable')
    } finally { audio.remove() }
  })
  assert.ok(Math.abs(duration-0.01) < 0.001)
  const styled = await pixel.evaluate(async anchor => {
    const sheet = document.createElement('style')
    sheet.textContent = `@media all { .clock-css-pixel { background-image:url('./clock/pixel.png?sheet') !important } }
      @font-face { font-family: ClockFixture; src:url(/clock/font.woff2) format('woff2') }`
    const sample = document.createElement('span')
    sample.className = 'clock-css-pixel'
    sample.style.maskImage = 'url(/clock/pixel.png?inline)'
    document.head.append(sheet)
    // CSS-in-JS may add rules after the original DOM insertion was observed.
    await new Promise(resolve => setTimeout(resolve,0))
    sheet.sheet.insertRule('.clock-css-pixel { border-image-source:url(/clock/pixel.png?rule) }',2)
    anchor.after(sample)
    try {
      for (let i=0; i<100; i++) {
        const background = getComputedStyle(sample).backgroundImage
        const mask = getComputedStyle(sample).maskImage
        const font = sheet.sheet.cssRules[1].style.getPropertyValue('src')
        if ([background,mask,font,getComputedStyle(sample).borderImageSource].every(value => value.includes('blob:'))) {
          const faces = await document.fonts.load('12px ClockFixture')
          const image = new Image()
          image.src = background.match(/blob:[^")]+/)[0]
          await image.decode()
          const expected = [image.src,mask.match(/blob:[^")]+/)[0],font.match(/blob:[^")]+/)[0]]
          const revoked = new Set()
          const revoke = URL.revokeObjectURL
          URL.revokeObjectURL = value => { revoked.add(value); revoke.call(URL,value) }
          try {
            sheet.remove()
            sample.remove()
            await new Promise(resolve => setTimeout(resolve,0))
            return [image.naturalWidth,faces.map(face => face.status),expected.every(value => revoked.has(value))]
          } finally { URL.revokeObjectURL = revoke }
        }
        await new Promise(resolve => setTimeout(resolve,50))
      }
      throw Error('CSS resource unavailable: '+[getComputedStyle(sample).backgroundImage,sample.style.maskImage,sheet.sheet.cssRules[1].cssText].join(' '))
    } finally {
      sheet.remove()
      sample.remove()
    }
  })
  assert.deepEqual(styled,[1,['loaded'],true])
  const linked = await pixel.evaluate(async anchor => {
    const link = document.createElement('link')
    link.rel = 'stylesheet'
    link.href = '/clock/themes/card.css'
    link.integrity = 'sha384-D1oIxJd0IaXDpto6ScUZ+PyOL40O1GbPNaK5TAoeQ07iZKxZlMrS7IdP540JuED1'
    const later = document.createElement('style')
    later.textContent = '.clock-linked { color:blue }'
    const sample = document.createElement('span')
    sample.className = 'clock-linked'
    const loaded = new Promise((ok,fail) => { link.onload = ok; link.onerror = () => fail(Error('Linked CSS refused')) })
    document.head.append(link,later)
    anchor.after(sample)
    try {
      await loaded
      for (let i=0; i<100; i++) {
        const style = getComputedStyle(sample)
        const src = style.backgroundImage.match(/blob:[^")]+/)?.[0]
        if (src) {
          const img = new Image()
          img.src = src
          await img.decode()
          const color = style.color
          link.media = 'not all'
          await new Promise(resolve => setTimeout(resolve,0))
          const inactive = getComputedStyle(sample).backgroundImage
          link.media = 'all'
          // Moving the existing link must also move its rules after the blue override.
          later.after(link)
          await new Promise(resolve => setTimeout(resolve,0))
          const moved = getComputedStyle(sample).color
          const refused = new Promise((ok,fail) => { link.onerror = ok; link.onload = () => fail(Error('Accepted a mismatched strongest digest')) })
          link.integrity = 'sha256-kfb1uEFmV4Xtry/JtRQedL3pKPBkcB2w43COzQpFPyk= sha512-zF/AY+d1eI6OWnM1Z5AsDWkBowjlaMox17KBk9eEk+c5revS3DQ38/ogokrt7Al1g/JKJ0lsmR8kI0vDb2NZCw=='
          await refused
          const rejected = getComputedStyle(sample).color
          link.remove()
          await new Promise(resolve => setTimeout(resolve,0))
          return [img.naturalWidth,color,inactive,moved,rejected,getComputedStyle(sample).backgroundImage]
        }
        await new Promise(resolve => setTimeout(resolve,50))
      }
      throw Error('Relative image in linked stylesheet did not load')
    } finally {link.remove(); later.remove(); sample.remove()}
  })
  assert.deepEqual(linked,[1,'rgb(0, 0, 255)','none','rgb(255, 0, 0)','rgb(0, 0, 255)','none'])
  const input = page.locator('.message-input')
  await input.fill('Store this picture for my plugin')
  await input.evaluate(el => {
    const bytes = Uint8Array.from(atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC'),c => c.charCodeAt(0))
    const transfer = new DataTransfer()
    transfer.items.add(new File([bytes],'picture.png',{type:'image/png'}))
    el.dispatchEvent(new ClipboardEvent('paste',{bubbles:true,clipboardData:transfer}))
  })
  await page.locator('.input-thumb-remove').waitFor()
  await input.press('Enter')
  await page.getByText('model finished',{exact:true}).last().waitFor()
  await input.fill('/inspect-session-image')
  await page.locator('.slash-row').filter({hasText:'Inspect the last session image'}).click()
  await input.press('Enter')
  await page.getByText('Plugin received the session PNG',{exact:true}).waitFor()
  await pixel.evaluate(async (_,integrity) => {
    const sheet = document.createElement('link')
    sheet.rel = 'stylesheet'
    sheet.href = '/clock/themes/card.css'
    sheet.integrity = integrity
    await new Promise((ok,fail) => {
      sheet.onload = ok
      sheet.onerror = () => fail(Error('Expected verified sheet before revocation'))
      document.head.append(sheet)
    })
  },'sha384-D1oIxJd0IaXDpto6ScUZ+PyOL40O1GbPNaK5TAoeQ07iZKxZlMrS7IdP540JuED1')
  const catalog = await page.evaluate(async session => (await fetch('/plugins/dsh/browser?session='+encodeURIComponent(session))).json(),process.env.TEST_SESSION)
  const binding = {session:process.env.TEST_SESSION,generation:catalog.generation,packageName:'web-clock',
    digest:catalog.modules.find(module => module.name === 'web-clock').digest,path:'/clock/themes/card.css',method:'GET'}
  await page.locator('.sidebar-settings-btn:visible, .rail-btn-settings:visible').first().click()
  await page.getByRole('button',{name:'DSH plugins',exact:true}).click()
  const pkg = page.locator('section').filter({has:page.getByText('web-clock',{exact:true})})
  await pkg.getByText('Manage',{exact:true}).click()
  const response = page.waitForResponse(r => r.url().endsWith('/plugins/dsh') && r.request().method() === 'POST')
  await pkg.getByRole('button',{name:'Revoke trust',exact:true}).click()
  assert.equal((await response).status(),204)
  await page.locator('iframe[title="Clock overlay"]').waitFor({state:'detached'})
  const stale = await page.evaluate(async body => (await fetch('/plugins/dsh/browser/exchange',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)})).ok,binding)
  assert.ok(!stale,'Retired stylesheet route was still available')
} catch (error) {
  console.error((await page.locator('body').innerText()).slice(-3000))
  throw error
} finally {
  await browser.close()
}
