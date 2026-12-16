// The host owns the occupied dock panes. Both halves must fit a 100px tab
// after the workbench divider takes its share of the measured content width.
export const dshDividerWidth = 8;

export function canSplitDshPane(occupied: ReadonlySet<string>, target: string, width: number): boolean {
  return occupied.size === 1 && occupied.has(target) &&
    (width <= 0 || width >= 2 * 100 + dshDividerWidth);
}

export function defaultFloatRect(openFloats:number) {
  const offset = openFloats * 24;
  return {x:160+offset,y:120+offset,width:380,height:300};
}
