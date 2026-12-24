-- Orders table.
CREATE TABLE orders (
  id INT PRIMARY KEY,
  total DECIMAL(10, 2)
);

CREATE VIEW big_orders AS
SELECT * FROM orders WHERE total > 100;

CREATE INDEX idx_orders_total ON orders (total);

CREATE FUNCTION add_tax(x INT) RETURNS INT
AS $$ SELECT x + 1 $$ LANGUAGE sql;

SELECT * FROM orders;
