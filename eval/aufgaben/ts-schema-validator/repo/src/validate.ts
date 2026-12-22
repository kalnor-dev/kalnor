export interface Schema {
  type: "string" | "number" | "boolean" | "array" | "object";
  nullable?: boolean;
  enum?: unknown[];
  minLength?: number;
  maxLength?: number;
  pattern?: string;
  min?: number;
  max?: number;
  integer?: boolean;
  items?: Schema;
  minItems?: number;
  properties?: Record<string, Schema>;
  required?: string[];
  additionalProperties?: boolean;
}

export interface Fehler {
  pfad: string;
  code: string;
}

export function validate(schema: Schema, wert: unknown): Fehler[] {
  throw new Error("nicht implementiert");
}
