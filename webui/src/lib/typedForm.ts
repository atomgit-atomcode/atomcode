/** Whether a text field holds something other than what it was opened with. */
export function hasTyped(fields: Iterable<Element> | undefined): boolean {
  return Array.from(fields ?? []).some(field => {
    // Only text fields have a starting text; buttons and lists do not.
    const { value, defaultValue } = field as HTMLInputElement;
    return defaultValue !== undefined && value !== defaultValue;
  });
}
