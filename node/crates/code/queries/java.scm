(class_declaration name: (identifier) @name) @def.class
(record_declaration name: (identifier) @name) @def.struct
(interface_declaration name: (identifier) @name) @def.interface
(annotation_type_declaration name: (identifier) @name) @def.interface
(enum_declaration name: (identifier) @name) @def.enum
(method_declaration name: (identifier) @name) @def.method
(constructor_declaration name: (identifier) @name) @def.method
(field_declaration
  (modifiers "final")
  declarator: (variable_declarator name: (identifier) @name)) @def.const
