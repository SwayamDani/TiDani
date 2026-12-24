; Captures: @def.<kind> on the declaration, @name on its name. Later patterns win.
(function_definition name: (identifier) @name) @def.function
(class_definition name: (identifier) @name) @def.class

; UPPER_CASE assignments at module or class level are constants.
(module
  (expression_statement
    (assignment left: (identifier) @name (#match? @name "^[A-Z][A-Z0-9_]*$"))) @def.const)
(class_definition
  body: (block
    (expression_statement
      (assignment left: (identifier) @name (#match? @name "^[A-Z][A-Z0-9_]*$"))) @def.const))
