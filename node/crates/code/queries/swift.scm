(class_declaration declaration_kind: "class" name: (_) @name) @def.class
(class_declaration declaration_kind: "struct" name: (_) @name) @def.struct
(class_declaration declaration_kind: "enum" name: (_) @name) @def.enum
(class_declaration declaration_kind: "extension" name: (_) @name) @def.impl
(protocol_declaration name: (_) @name) @def.trait
(function_declaration name: (simple_identifier) @name) @def.function
(protocol_function_declaration name: (simple_identifier) @name) @def.function
(typealias_declaration name: (_) @name) @def.type
(source_file
  (property_declaration
    name: (pattern bound_identifier: (simple_identifier) @name)) @def.const)
