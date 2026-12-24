(function_definition name: (word) @name) @def.function
(program
  (variable_assignment name: (variable_name) @name (#match? @name "^[A-Z][A-Z0-9_]*$")) @def.const)
(program
  (declaration_command
    (variable_assignment name: (variable_name) @name (#match? @name "^[A-Z][A-Z0-9_]*$"))) @def.const)
