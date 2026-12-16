// The iframe keeps the shell viewport so position:fixed resolves as it does in
// DSH. Clip the embedding element to the regions the plugin actually occupies.
export function observeOverlay(port, mount) {
  document.body.style.margin = '0'
  let frame, timer, previous
  const observed = new Set()
  const resize = new ResizeObserver(schedule)
  function schedule() {
    // Chrome can suspend animation frames while the embedding clip is empty.
    if (!timer) timer = setTimeout(measure,0)
  }
  function measure() {
    clearTimeout(timer)
    timer = undefined
    cancelAnimationFrame(frame)
    frame = undefined
    const rectangles = new Set()
    let interactive = false
    const current = new Set()
    for (const element of document.body.querySelectorAll('*')) {
      if (element === mount || element.matches('script,style,link,template')) continue
      const style = getComputedStyle(element)
      if (style.display === 'none' || style.visibility !== 'visible' || element.checkVisibility?.({opacityProperty:true}) === false) continue
      current.add(element)
      if (!observed.has(element)) resize.observe(element)
      // Transparent layout wrappers can span the whole shell around a small
      // fixed-position control. Only their painted descendants need a region.
      if (style.backgroundColor === 'rgba(0, 0, 0, 0)' &&
          style.backgroundImage === 'none' && style.boxShadow === 'none' &&
          // Pointer-driven controls can paint nothing over separate artwork.
          !(style.pointerEvents !== 'none' && style.touchAction === 'none') &&
          !element.matches('button,a,input,textarea,select,svg,canvas,img,video,picture,iframe,object,[tabindex],[role="button"]') &&
          ![style.borderTopWidth,style.borderBottomWidth,style.borderLeftWidth,style.borderRightWidth].some(width => parseFloat(width) > 0) &&
          !['::before','::after'].some(pseudo => !['none','normal'].includes(getComputedStyle(element,pseudo).content)) &&
          !Array.from(element.childNodes).some(node => node.nodeType === Node.TEXT_NODE && node.textContent.trim())) continue
      for (const rect of element.getClientRects()) {
        const left = Math.max(0, Math.floor(rect.left)), top = Math.max(0, Math.floor(rect.top))
        const right = Math.min(innerWidth, Math.ceil(rect.right)), bottom = Math.min(innerHeight, Math.ceil(rect.bottom))
        if (right <= left || bottom <= top) continue
        rectangles.add([left,top,right,bottom].join(','))
        interactive ||= style.pointerEvents !== 'none'
      }
    }
    for (const element of observed) if (!current.has(element)) resize.unobserve(element)
    observed.clear()
    for (const element of current) observed.add(element)
    const snapshot = JSON.stringify([interactive,...rectangles])
    if (snapshot !== previous) {
      previous = snapshot
      port.postMessage({type:'atomcode.dsh.overlay-bounds',interactive,
        rects:Array.from(rectangles, value => value.split(',').map(Number))})
    }
    if (document.getAnimations().some(animation => animation.playState === 'running')) frame = requestAnimationFrame(measure)
  }
  const mutations = new MutationObserver(schedule)
  mutations.observe(document.body,{childList:true,subtree:true,attributes:true,characterData:true})
  const events = ['resize','scroll','animationstart','transitionrun']
  for (const event of events) addEventListener(event,schedule,true)
  schedule()
  addEventListener('pagehide',() => {
    clearTimeout(timer)
    mutations.disconnect()
    resize.disconnect()
    cancelAnimationFrame(frame)
    for (const event of events) removeEventListener(event,schedule,true)
  },{once:true})
}
