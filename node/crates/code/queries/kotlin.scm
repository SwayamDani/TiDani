(class_declaration name: (identifier) @name) @def.class
(class_declaration "interface" name: (identifier) @name) @def.interface
(class_declaration (modifiers (class_modifier "enum")) name: (identifier) @name) @def.enum
(object_declaration name: (identifier) @name) @def.object
(function_declaration name: (identifier) @name) @def.function
(type_alias (identifier) @name) @def.type
(property_declaration
  (modifiers (property_modifier "const"))
  (variable_declaration (identifier) @name)) @def.const
