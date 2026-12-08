export const NOTHING = { action: 'nothing' };
export function isRecord(value) {
    return typeof value === 'object' && value !== null && !Array.isArray(value);
}
export function nonEmptyString(value) {
    return typeof value === 'string' && value.length > 0 ? value : undefined;
}
