<?php
namespace App\Models;

use Foo\Bar;

const MAX = 10;

/** A user. */
class User extends Model implements Jsonable
{
    const TABLE = 'users';
    public $name;

    public function __construct($name) { $this->name = $name; }

    public static function find($id) { return null; }
}

interface Jsonable { public function toJson(); }

trait Loggable { public function log($m) {} }

enum Suit { case Hearts; }

function helper($x) { return $x; }
