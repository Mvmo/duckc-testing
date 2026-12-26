# Error codes

Every diagnostic has a code. `dargo explain E0201` prints its section.

## E0101: unexpected token

The parser found a token that cannot appear at this position.

```duck
fn %%
```

Check for a missing name, bracket or semicolon right before the reported position.

## E0102: unterminated literal or block

A string, character, format string, `go { ... }` or `tsx { ... }` block, or markup element is still open when the file ends.

```duck
fn main() {
    let greeting = "hello;
}
```

Close the literal (`"`, `'`), the block (`}`) or the element (`</div>`) that the diagnostic points at.

## E0103: invalid literal

A literal is malformed: an unknown escape sequence such as `"\q"`, a character literal that does not hold exactly one character, or a number that does not fit into its type, such as `300` as a `Byte`.

```duck
fn main() {
    let letter = 'ab';
}
```

Supported escapes are `\0 \\ \n \t \r \" \' \{ \}` and `\u{1f986}` with the hexadecimal number of a character.

## E0105: closing tag does not match

Every element is closed by a tag with the same name (ADR 0006):

```duck
fn Title(props: { text: String }) -> Html {
    <h1>{props.text}</span>
}
```

Close the element with `</h1>`. Void elements such as `<br>`, `<img>` and `<input>` need no closing tag, and `<Name />` closes itself.

## E0106: code nested too deeply

Expressions, types, patterns, blocks and markup can be nested 1000 levels deep. In a chain such as `a + b + c`, every operator is one level.

```text
const TOTAL: Int = 1 + 1 + 1 + ...;   // more than 1000 numbers
```

Code like this usually comes from a program. Split it into several variables or functions, or put the values into an array and use a loop.

## E0201: mismatched types

A value has a type that is not compatible with the type required at this position.

```duck
fn main() {
    let count: Int = "three";
}
```

For ducks, the given value must provide every field the required duck lists, with compatible types. For unions, the value must match one of the variants.

A block has the value of its last expression without `;`. With a `;` behind it, the block has no value, which is `()`:

```duck
fn answer() -> Int {
    42;
}
```

Remove the `;`:

```duck
fn answer() -> Int {
    42
}
```

## E0202: cannot infer the element type of an empty array

An empty array literal `[]` has no elements to infer its type from, and nothing else says it here:

```duck
fn main() {
    const names = [];
    std::io::println(names.len());
}
```

Usually the type comes from somewhere: from what the variable is used for later (`names.push("Ada")`, `return names;`), from the values next to it in an array, a `match` or an `if`, or from the parameter it is passed to. Otherwise annotate the binding (`let names: String[] = [];`) or use `as` (`[] as String[]`).

## E0203: operator cannot be applied to these types

The operator is not defined for the operand types.

```duck
fn main() {
    const count: Int | .none = 3;
    if count != .none {
        count + 1;
    }
}
```

An operator works on values, not on a union of them, and a comparison does not take the value out of the union. `match` does:

```duck
const next = match count {
    .none => 0,
    number: Int => number + 1,
};
```

For an option (`.some(T) | .none`), `count.or_else(0) + 1` is shorter.

`==` and `!=` need types that can hold the same value, so `"1" == 1` is an error, too.

`+` adds numbers and joins texts; other values go into a text with an f-string: `f"{name}: {count}"`.

Structs compare field by field, or with their own `eq` and `ord`. Such a method has to look like the derived one: `fn eq(other: &Self) -> Bool` and `fn ord(other: &Self) -> .smaller | .equal | .greater`. A struct that holds a function cannot be compared, and one that holds a union has no order.

## E0204: unknown field

The accessed field does not exist on the type, or a type index names a field the type does not have.

```duck
type User = { name: String };
type Email = User[.email];
```

## E0205: field access on a type without fields

Field access (`value.field`) is only possible on structs, ducks and tuples. The same types can be joined with `A & B`, except for tuples.

```duck
fn main() {
    let count = 5;
    count.value;
}
```

## E0206: invalid type index

A type index `T[...]` must use a tag naming a field for ducks and structs (`User[.name]`) and `Int` for arrays (`String[][Int]`). A type parameter cannot be indexed.

```duck
type Name = { name: String }[Int];
```

## E0207: non-exhaustive match

A `match` must handle every variant of the matched type. Arms with a condition (`if ...`) do not count as covering their variant.

```duck
fn describe(value: Int | String) {
    match value {
        number: Int => std::io::println("number"),
    }
}
```

Add the missing arms or a `_` arm.

## E0208: `main` is missing or has a wrong signature

A program starts with `fn main()` in its root module. It takes no parameters and returns nothing.

```duck
fn main() -> String {
    return "Hallo, Welt";
}
```

## E0209: wrong number of arguments

A call passes more or fewer arguments than the function has parameters.

```duck
fn greet(name: String) {}

fn main() {
    greet("Duck", "again");
}
```

With the pipe, the value on the left counts as the first argument: `name -> greet()` passes one argument.

## E0210: missing struct field

A struct literal must give every field of the struct a value; Duck has no default field values.

```duck
struct Point { x: Int, y: Int }

fn main() {
    const origin = Point { x: 0 };
}
```

For an optional value, declare the field with a union such as `Int | .none` and write `y: .none`.

## E0211: type is not serializable

A value crosses a boundary where it is written out as data and read back: the props of a client component and the arguments of an action. Functions and Go values cannot be serialized; neither can server-rendered `Html`.

```duck
component Button(props: { label: String, on_click: fn() }) tsx {
    return <button>{props.label}</button>;
}
```

The label names the part that is not serializable. Pass data instead, and let the component do the work: here, call a server action from the component instead of passing a function.

Serializable are numbers, `Bool`, `String`, `Char`, tags (with serializable payloads), arrays, tuples, unions, ducks and structs made of those. A generic parameter is decided when it is known.

## E0212: generic function does not work with these types

Generic bodies are checked per instantiation: `fn show<T>(value: T) { println(value) }` is valid, and every call checks the body again with the types it passes. If the body does not work with those types, the call is the error.

```duck
fn twice<T>(value: T) -> Int {
    value * 2
}

fn main() {
    twice("duck"); // `String * Int` does not exist
}
```

The primary label is the call; secondary labels show what fails in the body (at most three, the rest is counted in a note). When a generic function calls another one, the error is reported at every call along the chain, so the outermost call names the types you wrote.

Fix the call (pass a type the body works with) or the body. Errors in a generic body that do not depend on its parameters are reported once, in the body, as usual.

## E0213: unknown method

The value has no method of this name: not declared in its struct, not added with `extend`, and not one of the built-in methods.

```duck
struct Task { name: String, run: fn() -> Int }

fn main() {
    const task = Task { name: "build", run: fn() -> Int { 1 } };
    task.start();
    task.hash();
}
```

Built-in methods:

- `to_string()`, `clone()`, `hash()`, `eq(other: &Self)` and `ord(other: &Self)` exist for every value whose parts have them, so for most structs without a word. Functions and `Html` have no `hash`, `eq` and `ord`, and unions have no `ord`. A struct can declare its own; that one also counts where the struct is part of another value.
- `to_json()` exists for a struct only with `[auto(ToJson)]`, and only if the structs inside it have it too, so that nothing secret gets out by accident.
- Arrays have `len()` and `iter()`, and the methods in `std/col/col.duck`.

A frequent cause is chaining after a method that returns nothing: `list.push(1).push(2)` calls `push` on `()`. Since ADR 0002, methods that change their value return nothing; write the calls one by one.

Methods of Go values and of generic parameters are not checked until the type is known.

## E0214: tag with and without payload in one union

Within one union a tag name has one shape (ADR 0001, rule 2). Tags of the same name merge their payloads (`.some(Int) | .some(String)` is `.some(Int | String)`), so `match` can dispatch on the name alone; a name that appears both bare and with a payload cannot be merged.

```duck
type Lookup = .none | .none(String);
```

Give the variants different names (`.none | .missing(String)`), or use the payload form everywhere.

## E0215: `?` needs one `.ok(_)` or `.some(_)` variant

`value?` (ADR 0001, rule 5) continues with the payload of the success variant and returns every other variant early. The value's type must have exactly one success variant: `.ok(_)` or `.some(_)`.

```duck
fn first_digit(text: String) -> Int | .none {
    const parsed: Int | String = 1;
    parsed?;   // neither `.ok(_)` nor `.some(_)`
    .none
}
```

Return a tagged result from the function you call (`.ok(T) | .err(E)` or `.some(T) | .none`), or handle the cases with `match`.

The variants returned early must fit the function's return type; otherwise the error is E0201 at the `?`.

## E0216: type not allowed in an `extern go` function

An `extern go fn` is implemented in a companion Go file (ADR 0004). Only types whose Go form is fixed can cross that boundary: `Int`, `UInt`, `Byte`, `Float`, `Bool`, `Char`, `String`, `()`, arrays, tuples, functions of these, `go "..."` types and type parameters.

```duck
extern go fn file_size(path: String) -> Int | .err;
```

Structs, ducks, unions, tags and references have generated Go forms that Go code must not depend on. Return ABI values and build the Duck value in Duck:

```duck
extern go fn file_size(path: String) -> (Int, Bool);

fn size(path: String) -> Int | .err {
    const stat = file_size(path);
    if stat.1 { stat.0 } else { .err }
}
```

## E0217: value cannot be inserted into markup

An interpolation `{...}` in markup, and the body of a `{for ...}` or `{if ...}` there, must have a type that has an HTML form (ADR 0006):

| Where | Allowed |
|---|---|
| text | `String` (escaped), `Int`, `UInt`, `Float`, `Bool`, `Char`, `Byte`, `Html`, `Html[]` |
| attribute value | the same, except `Html` and `Html[]`; also a union of these with `.none`, which writes no attribute |

```duck
fn Profile(props: { user: { name: String } }) -> Html {
    <p>{props.user}</p>
}
```

Insert a field (`{props.user.name}`) or convert the value with `to_string()`. To insert HTML that is already safe, use `std::web::raw(text)`.

## E0218: `extend` block does not bind its type parameters

The methods of `extend<T> ...` work for every type `T`. A call gets `T` from the type of the value it is called on, so the extended type has to contain each type parameter, and it has to be more than the parameter itself.

```duck
extend<T, E> T[] {
    fn second() -> T {
        self[1]
    }
}
```

Remove the parameter, or give it to the method that needs it:

```duck
extend<T> T[] {
    fn second() -> T {
        self[1]
    }

    fn map_second<E>(change: fn(T) -> E) -> E {
        change(self[1])
    }
}
```

A method for values of all types is a generic function: `fn describe<T>(value: T) -> String`.

A reference (`extend &Int`) cannot be extended: the methods of `Int` can be called on references too.

## E0219: pattern that never matches (warning)

No value of the matched type can fit this pattern, so its arm never runs. Most of the time a tag is misspelled.

```duck
fn name(light: .red | .green) -> String {
    match light {
        .red => "stop",
        .green => "go",
        .gren => "go",
    }
}
```

Correct the pattern or remove the arm:

```duck
fn name(light: .red | .green) -> String {
    match light {
        .red => "stop",
        .green => "go",
    }
}
```

The warning does not appear for values whose type is a type parameter or comes from Go.

## E0220: type without an end

A type alias may mention itself (ADR 0009), but only where the inner type ends at some point. This one needs another `Node` for every `Node`:

```duck
type Node = { value: Int, next: Node };
```

Give it a case without another one:

```duck
type Node = { value: Int, next: Node | .none };
```

A struct needs the same: `struct Node { value: Int, next: Node | .none }`.

The same error appears

- if an alias is itself or an array, tuple, function or reference of itself (`type Loop = Loop[]`), because writing the type out never stops;
- if its type arguments grow (`type Grows<T> = .end | .next(Grows<T[]>)`), also in a struct;
- if a type is looked up in itself, as in `const size: typeof size = 1;`, `struct User { id: User[.id] }` or `type Node = { key: keyof Node }`;
- if a union contains another union with itself (`type List = .end | .next(List | Int)`). Wrap the inner one in a tag: `.next(.list(List) | .number(Int))`.

A generic function that calls itself with a larger type, such as `grow([value])` in `fn grow<T>(value: T)`, has no end either.

## E0221: type argument that cannot be inferred

The type arguments of a generic function come from its arguments, from the type its result has to have, or from what happens later to the variable that holds the result (`ages.set("Ada", 36)`). Here nothing says what `K` and `V` are:

```duck
use std::col::Map;

fn main() {
    const ages = Map::new();
}
```

`let count;` has this error too, because nothing says what type `count` has.

Write the type argument, or give the variable a type:

```duck
use std::col::Map;

fn main() {
    const ages = Map::new<String, Int>();
    const other: Map<String, Int> = Map::new();
}
```

The same holds for a generic function that is used as a value: `const same: fn(Int) -> Int = identity;`, and for inline Go with a value: `go { $ = 1 } as Int`. `typeof identity` is this error too, because a generic function has more than one type.

## E0222: invalid schema

A `schema` is a struct whose fields have rules (ADR 0010). It describes a form, so its fields hold what a form can send: `String`, numbers, `Bool`, unions of tags without payloads, and each of them except `Bool` with `| .none`.

```duck
schema SignUp {
    name: String(min: "2", longest: 40),
    friends: String[],
}
```

Here `min` needs a number, there is no rule `longest`, and no form field holds an array:

```duck
schema SignUp {
    name: String(min: 2, max: 40),
    friend: String | .none,
}
```

| Rule | Types |
|---|---|
| `min`, `max` | `String` (number of characters), numbers |
| `pattern: "..."` | `String`; a regular expression for the whole text |
| `format: "email"`, `format: "url"` | `String` |

The error also appears for a schema without fields, and for `Form<T>` if `T` is not a schema.

## E0223: invalid action

An `action` is a function that a page may call (ADR 0011). An event attribute in braces takes such a call, and nothing else:

```duck
fn delete_todo(id: Int) -> Html { std::web::raw("") }

fn Row(props: { id: Int }) -> Html {
    <button onclick={delete_todo(props.id)}>Delete</button>
}
```

`delete_todo` is an ordinary function, so nobody outside the program may call it. If that is intended, declare it as an action:

```duck
action delete_todo(id: Int) -> Html { std::web::raw("") }
```

JavaScript is written as text: `onclick="window.print()"`.

The error also appears for an action

- with a parameter that cannot be sent: functions, Go values, `Html`, references. `Req` and `&Res` are allowed; the server fills them in and they are left out in the event attribute;
- that returns something that cannot be sent, such as a function, or a union that mixes `Html` with data;
- with type parameters.

An event attribute cannot call an action that returns data (`-> Int`); such actions are for client components, which import them from `duck:actions` (ADR 0012).

The events are `onclick`, `ondblclick`, `onsubmit`, `onchange`, `oninput`, `onfocus` and `onblur`.

## E0224: invalid component script

The body of a `component ... tsx` is TypeScript with JSX (ADR 0012). It is translated with the program, so its syntax errors are reported like those of Duck:

```duck
component Counter() tsx {
    const [count, setCount] = useState(0;
    return <button>{count}</button>;
}
```

The error also appears for an import that nobody can answer. A component can import

- `preact` and `preact/hooks` (the hooks are also available without an import);
- a library in the project's `vendor/`, which `dargo vendor canvas-confetti@1.9.3` downloads;
- actions of the program, by name: `import { add_todo } from "duck:actions"`. Only functions declared with `action` count.

A component returns its markup at once, so `await` cannot stand in its body, only in an `async` function inside it. Load in `useEffect` and keep the answer with `useState`:

```duck
action greeting() -> String { "Hello" }

component Greeting() tsx {
    import { greeting } from "duck:actions";
    const [text, setText] = useState<string | null>(null);
    useEffect(() => {
        greeting().then(setText);
    }, []);
    return <span>{text ?? "loading ..."}</span>;
}

fn main() {}
```

The action has to return data: one that returns `Html` changes the page itself and gives the component nothing.

Other components need no import, only their name. A component cannot export anything.

Types are not checked here, but by `dargo check --client` (E0225).

## E0225: type error in a component script

`dargo check --client` lets TypeScript check the bodies of the client components (ADR 0012). The language server does it too when a file is opened or saved. It knows the types of the props, of the other components and of the actions, all taken from the Duck code:

```duck
action next_number(current: Int) -> { value: Int } { { value: current + 1 } }

component Counter(props: { start: Int }) tsx {
    import { next_number } from "duck:actions";
    const [count, setCount] = useState(props.start);
    return <button onClick={async () => setCount((await next_number(count)).valeu)}>{count}</button>;
}
```

`next_number` returns a `value`, not a `valeu`. The number after `TS` in the message is TypeScript's own code for the problem.

Duck types look like this in TypeScript:

| Duck | TypeScript |
|---|---|
| `Int`, `UInt`, `Byte`, `Float` | `number` |
| `String`, `Char` | `string` |
| `Bool` | `boolean` |
| `T[]` | `T[]` |
| `(A, B)` | `[A, B]` |
| `.done` | `"done"` |
| `.failed(String)` | `{ failed: string }` |
| structs and `{ ... }` | objects with the same fields |

An action returns a `Promise`; one that answers with `Html` returns `Promise<void>`.

## E0226: ignored error (warning)

The value of this statement can be an `.err`, and nothing looks at it. If it fails, nobody notices. Here the program ends without a message when the port is taken:

```duck
use std::web::HttpServer;

fn main() {
    HttpServer::new(.verbose).listen(":8080");
}
```

Handle the error with `match` or `.expect("...")`, or pass it on with `?`:

```duck
use std::web::HttpServer;

fn main() {
    HttpServer::new(.verbose).listen(":8080").expect("cannot serve at :8080");
}
```

With `async` and `defer`, only the last call runs later: `async server.listen(":8080").expect("...")` would wait for `listen`. Use a block, which runs later as a whole: `async { server.listen(":8080").expect("..."); }`.

`.if_err(fn(failure) { ... })` counts as handling too. `const _ = ...;` says that the error does not matter.

## E0227: `break` or `continue` outside of a loop

`break` and `continue` need a loop around them. A function without a name and a block after `async` or `defer` are functions of their own, so they cannot leave a loop outside:

```duck
fn check_all(names: String[]) {
    for name in names {
        async {
            if name == "" { break; }
        }
    }
}
```

Use `return` to leave the function or block:

```duck
fn check_all(names: String[]) {
    for name in names {
        async {
            if name == "" { return; }
        }
    }
}
```

## E0228: a loop over a value without elements

`for` runs over an array, a `std::col::Iter`, or a value with an `iter()` method. This one has no elements:

```duck
fn main() {
    for number in 5 {
        std::io::println(f"{number}");
    }
}
```

`Iter::range` counts:

```duck
use std::col::Iter;

fn main() {
    for number in Iter::range(0, 5) {
        std::io::println(f"{number}");
    }
}
```

## E0229: a value without elements cannot be indexed

`value[index]` takes an element of an array. Other values have fields and methods instead:

```duck
fn main() {
    const word = "duck";
    std::io::println(word[0]);
}
```

A string gives its parts through methods, and an array through `get`, which answers `.none` for an index that does not exist:

```duck
fn main() {
    const word = "duck";
    std::io::println(word.substring(0, 1).to_string());
    const names = ["Ada", "Alan"];
    std::io::println(names.get(0).to_string());
}
```

## E0230: the type of a global is not clear

A global without a written type must have a literal as its value: a number, a text, a character, `true`, `false` or a tag without payload. Other values can mean more than one type, and code in other files uses the global before its value is checked.

```duck
const NAMES = ["a", "b"];

fn main() {}
```

Write the type:

```duck
const NAMES: String[] = ["a", "b"];

fn main() {}
```

## E0231: ambiguous union in JSON (warning)

A tag without payload is written to JSON as its name. In a union with `String`, the tag and a text with the same letters look the same, and reading the JSON gives back the tag for both.

```duck
[auto(ToJson)]
struct Settings {
    width: .auto | String,
}

fn main() {}
```

Give the text its own tag, so that the two stay apart:

```duck
[auto(ToJson)]
struct Settings {
    width: .auto | .fixed(String),
}

fn main() {}
```

## E0232: a class that looks like a misspelled utility class (warning)

A word in `class="..."` is no utility class of the stylesheet, but it is almost one. The page gets no rule for it, so the element looks different than meant.

```duck
fn Card() -> Html {
    <div class="flx itms-center">Quak</div>
}

fn main() {}
```

Write the class the stylesheet knows:

```duck
fn Card() -> Html {
    <div class="flex items-center">Quak</div>
}

fn main() {}
```

Only words close to a utility class get the warning: one letter off for short classes, two for longer ones. Other unknown words may be classes of your own CSS, so they pass.

## E0233: a value that cannot be taken apart this way

`let`, `const` and `for` can take a value apart into names. A tuple binding needs a tuple with exactly as many elements, and a field binding needs a struct or duck.

```duck
fn main() {
    const (low, high) = (1, 2, 3);
    std::io::println(f"{low} {high}");
}
```

Name every element of the tuple, with `_` for the ones you do not need:

```duck
fn main() {
    const (low, _, high) = (1, 2, 3);
    std::io::println(f"{low} {high}");
}
```

A field that the struct or duck does not have is reported as E0204.

## E0234: route that cannot work (warning)

The route of `HttpServer.handle` and its handler do not fit together: the handler asks for a parameter the route does not have, the HTTP method is misspelled, or there is no path. Go also refuses a parameter that is not a name, `{path...}` before the end, and two routes that only differ in the names of their parameters.

```duck
use std::web::{HttpServer, Response};

fn main() {
    HttpServer::new(.quiet)
        .handle("GTE /tasks/{id}", fn(request) { Response::text(request.param("task")) })
        .listen(":8080")
        .expect("cannot start");
}
```

A route is a method, a space and a path. `{name}` stands for one part of the path, `{name...}` for the rest of it:

```duck
use std::web::{HttpServer, Response};

fn main() {
    HttpServer::new(.quiet)
        .handle("GET /tasks/{id}", fn(request) { Response::text(request.param("id")) })
        .listen(":8080")
        .expect("cannot start");
}
```

## E0235: wrong number of type arguments

A type with parameters needs one type for each of them, and a type without parameters takes none:

```duck
use std::col::Map;

fn count(words: Map<String>) -> Int {
    words.len()
}
```

Write them all: `Map<String, Int>`. In a call the types may be left out where the arguments show them, but there cannot be more than the function has: `first<Int>(numbers)`.

## E0236: calculation that always fails

The numbers written here have no result, so the program would stop at this place every time:

```duck
fn main() {
    const share = 100 / 0;
    const huge = 9223372036854775807 + 1;
    const last = [1, 2, 3][-1];
}
```

An `Int` reaches from -9223372036854775808 to 9223372036854775807. The last element of an array is `numbers.last()`.

If only the running program knows the numbers, a division by zero and an index out of range are panics instead, and a result that is too large wraps around.

## E0237: `return` or `?` outside of a function

The value of a global `const` or `let` is calculated when the program starts. There is no function around it that `return` or `?` could leave:

```duck
const PORT: Int = "8080".to_int()?;
```

Say what the value is otherwise, or calculate it in a function:

```duck
const PORT: Int = "8080".to_int().or_else(8080);
```

## E0238: something that is not a function is called

Only functions can be called, and `async` and `defer` need a call or a block, because they decide when it runs:

```duck
fn main() {
    const count = 3;
    count();
    const later = async 1 + 1;
}
```

Leave the parentheses out to read a value, and put a calculation into a block to run it later:

```duck
fn main() {
    const count = 3;
    std::io::println(count);
    const later = async { 1 + 1 };
}
```

## E0239: a variable that may not have a value yet

`let count: Int;` declares a variable that gets its value later. It can only be read where every way through the function has assigned to it:

```duck
fn describe(count: Int) {
    let text: String;
    if count > 10 { text = "many"; }
    std::io::println(text);
}
```

Assign to it on every way, or let the `if` give the value, which needs no separate declaration:

```duck
fn describe(count: Int) {
    const text = if count > 10 { "many" } else { "few" };
    std::io::println(text);
}
```

## E0240: a global that needs its own value

Globals get their values before `main` runs. This one would have to be known before it can be calculated:

```duck
const START: Int = next();

fn next() -> Int {
    START + 1
}

fn main() {}
```

It counts what the code mentions, also in functions that are called on the way. Write the value without it:

```duck
const START: Int = 1;

fn next() -> Int {
    START + 1
}

fn main() {}
```

## E0241: tuple with too many elements

A tuple has at most 8 elements:

```duck
fn main() {
    const colors = (1, 2, 3, 4, 5, 6, 7, 8, 9);
    std::io::println(colors);
}
```

Values of one type belong into an array. For others, a struct or a duck gives every part a name:

```duck
fn main() {
    const colors = [1, 2, 3, 4, 5, 6, 7, 8, 9];
    std::io::println(colors);
}
```

## E0301: assignment to an immutable binding

A `const` binding cannot be reassigned, not even from inside a lambda that captures it.

```duck
fn main() {
    const limit = 100;
    const raise = fn() {
        limit = 200;
    };
}
```

Use `let` for bindings that change. Lambdas may assign to captured `let` bindings.

## E0302: mutable access required

The operation changes a value, but the value is reached through a `const` binding or a reference (`&T`), which are read-only. Changing operations are assignments to a field or element, and calls of *mutating* methods: methods whose body changes `self`, directly or by calling another mutating method. Duck infers which methods are mutating (ADR 0002); the diagnostic points at the line that makes the method mutating.

```duck
struct Counter { count: Int } impl {
    fn increment() { self.count = self.count + 1; }
}

fn main() {
    const counter = Counter { count: 0 };
    counter.increment();
}
```

A field of a union (`shape.size`) and a field named by a key (`user[key]`) are read from a copy, so they cannot be changed either.

Declare the binding with `let`, or call the method on the owner instead of on a reference.

## E0303: assignment through a reference

References (`&T`) are read-only views of a value (ADR 0002). Writing through one, with `*reference = value` or `reference.field = value`, is not allowed.

```duck
fn main() {
    let number = 100;
    const view = &number;
    *view = 200;
}
```

Assign to the owning binding (`number = 200`) instead, or call a method on the owner.

This error wins over E0302: `const list = &[1]; list[0] = 2;` is E0303, because declaring `list` with `let` would not make the reference writable.

## E0304: method that changes `self` used as a value

`value.method` without a call is a function that keeps a copy of `value`. A method that changes `self` would change that copy, which nobody sees, so it cannot be used this way. Duck infers which methods change `self` (ADR 0002); the diagnostic points at the line.

```duck
struct Counter { count: Int } impl {
    fn increment() { self.count = self.count + 1; }
}

fn main() {
    let counter = Counter { count: 0 };
    let step = counter.increment;
    step();
}
```

Write a function that calls the method on the value itself:

```duck
let step = fn() { counter.increment(); };
```

## E0401: cannot find name

A name does not refer to anything in scope, or a path names something its module does not contain.

```duck
fn main() {
    println("hello");
}
```

Names come from, innermost first: locals and parameters, generic parameters and `Self`, the items and imports of the current module, and finally `std` and the built-in types. A module does not see the items of its parent module; write `::name` to start at the package root, or import the name with `use`. If an item with this name exists elsewhere, the diagnostic suggests the `use` that brings it in (here `use std::io::println;`).

## E0402: name defined multiple times

Two definitions in the same scope have the same name: two items of one module (in the same or different files of a directory module), an import that clashes with an item, or a repeated field, attribute, parameter, generic parameter, or method of one struct or `extend` block.

```duck
fn area() {}
fn area() {}
```

The names of dependencies and `std` are taken in every module of a package (ADR 0007): a module or type called like one of them is this error too. Rename it, or choose another key for the dependency in `dargo.toml`.

Types and values have separate namespaces, so a struct and a function may share a name, and a struct may have a static and an instance method of the same name (`Result::ok(value)` and `result.ok()`). Declaring a local again with `let` is shadowing and allowed.

## E0403: cannot load module

`module name;` loads the module from `name.duck` or from the directory `name/` next to the file that contains the declaration. Neither exists, both do, it cannot be read, or the file is already part of the package (for example a file that declares itself as a module).

```duck
module helpers; // no helpers.duck and no helpers/ directory
```

A directory module consists of all `.duck` files directly inside the directory. A directory without any is ignored if there is a `name.duck`. Its own `module` items refer to files and directories inside it.

## E0404: wrong kind of name

The name exists, but not as the kind of thing this position needs: a function where a type is expected, a struct where a value is expected, a module where a type is expected, a type that is no struct in front of `{ field: ... }`, or a function or variable before `::`.

```duck
struct Point { x: Int }

fn main() {
    let copy = Point;
}
```

Types and values live in separate namespaces. To create a struct value, write a struct literal (`Point { x: 0 }`); only modules and types can be followed by `::`, and `use` can only import from modules.

## E0405: inline Go uses a generated name (warning)

Inline Go (`go { ... }`) may use Duck locals and parameters by name, write its value to `$` and call packages imported with `use go` (ADR 0005). The names the compiler generates for Duck types, tags, functions and globals (`Tag__...`, `St_...`, `Fn_...`, `Duck_...`, `Gl_...`, `Json_...`) are not part of that contract and change with the compiler.

```duck
fn find(value: Int) -> Int | .none {
    go {
        if value < 0 {
            return Tag__none{}
        }
    }
    return value;
}
```

Build the Duck value in Duck, and call Go through an `extern go fn` (ADR 0004) that takes and returns ABI types:

```duck
fn find(value: Int) -> Int | .none {
    if value < 0 {
        return .none;
    }
    return value;
}
```

Warnings inside the standard library are not reported.

## E0406: ambiguous name

`extend` methods, and components used as tags in JSX, are found by their name alone. Code sees those of its own package first, then those of the package's direct dependencies and the standard library (ADR 0007). If one of these steps finds several, the compiler does not guess.

```duck
module german { extend Int { fn label() -> String { return "eins"; } } }
module english { extend Int { fn label() -> String { return "one"; } } }

fn main() {
    std::io::println(1.label());   // E0406
}
```

Rename one of the methods. If both come from dependencies, define a method of that name in your own package: it comes before those of the dependencies.

## E0407: inline Go cannot reach a variable (warning)

Inline Go (`go { ... }`) sees Duck variables under their Duck name, except for names that Go reserves or that the generated code relies on, such as `map`, `len`, `type` or `string` (ADR 0005). Such a variable has another name in the generated code, and the word in the block means what it always means in Go.

```duck
use go "fmt";

fn main() {
    let len = 3;
    go { fmt.Println(len) }
}
```

Rename the variable:

```duck
use go "fmt";

fn main() {
    let length = 3;
    go { fmt.Println(length) }
}
```

## E0408: name in a pattern with alternatives

The arm of `pattern | pattern` runs if one of the patterns matches. A name in only one of them would sometimes have no value, so alternatives cannot bind names (ADR 0008).

```duck
fn size(shape: .square(Int) | .line(Int) | .point) -> Int {
    match shape {
        .square(length) | .line(length) => length,
        .point => 0,
    }
}
```

Write an arm for each alternative, or `_` if the value does not matter:

```duck
fn size(shape: .square(Int) | .line(Int) | .point) -> Int {
    match shape {
        .square(length) => length,
        .line(length) => length,
        .point => 0,
    }
}
```

## E0409: unused variable (warning)

The variable gets a value, but nothing reads it or changes it afterwards. Often it is left over from a change, or the name is misspelled where it is used.

```duck
fn main() {
    const total = 3;
    std::io::println("done");
}
```

Remove it, or use it:

```duck
fn main() {
    const total = 3;
    std::io::println(f"{total} done");
}
```

A name that starts with `_` says that the value is not needed, as in `for _row in rows { ... }`. Parameters never get the warning, because a function passed to another often has to take a value it does not use.

## E0410: unused import (warning)

A name in a `use` item is never used in the module.

```duck
use std::io::{print, println};

fn main() {
    println("hello");
}
```

Remove it from the `use` item:

```duck
use std::io::println;

fn main() {
    println("hello");
}
```

## E0411: global variable (warning)

A `let` outside of functions can be changed from everywhere. In a web server, requests are answered at the same time, and two of them may change the variable at once; one of the changes is then lost, or the program stops with a Go error.

```duck
let visits: Int = 0;

fn count_visit() {
    visits += 1;
}

fn main() {
    count_visit();
}
```

Keep the value in a `Mutex`, which lets one change happen at a time:

```duck
use std::sync::Mutex;

const visits: Mutex<Int> = Mutex::new(0);

fn count_visit() {
    const _ = visits.update(fn(count) { count + 1 });
}

fn main() {
    count_visit();
}
```

If the value never changes, make it a `const`.

## E0412: private item

The code names a definition that is marked `private` in another module. A `private` definition can be named only in the module that contains it and in the modules inside that one; a `private` method can be called only there.

```duck
module bank {
    private fn audit() -> Int {
        42
    }
}

fn main() {
    const total = bank::audit();
}
```

Call something the module offers for this, or remove `private` if the definition is meant to be used outside:

```duck
module bank {
    fn audit() -> Int {
        42
    }
}

fn main() {
    const total = bank::audit();
}
```

## E0413: file without a module (warning)

A Duck file in `src/` of a project belongs to no program and no library. The compiler only reads files that a `module` declaration leads to, so mistakes in this one stay unnoticed.

```text
src/main.duck
src/git.duck      <- nothing says `module git;`
```

Declare the module in the file that uses it, usually `src/main.duck`:

```duck
module git {
    fn head() -> String {
        "main"
    }
}

fn main() {
    std::io::println(git::head());
}
```

With a file `src/git.duck`, `module git;` takes the place of the block. A directory `src/git/` with several files is one module `git`, too.

## E0414: change that nothing reads (warning)

A variable is changed, but its value is never read, so the change has no effect.

Arrays and structs are values: a function gets a copy of its arguments, and a `for` loop a copy of each element. Changing the copy leaves the original as it was.

```duck
fn add_total(amounts: Int[]) {
    amounts.push(100);
}

fn main() {
    const amounts = [40, 60];
    add_total(amounts);
    std::io::println(amounts.len());
}
```

Return the changed value:

```duck
fn with_total(amounts: Int[]) -> Int[] {
    amounts.push(100);
    amounts
}

fn main() {
    const amounts = with_total([40, 60]);
    std::io::println(amounts.len());
}
```

In a loop, change the element in its array:

```duck
fn main() {
    let amounts = [40, 60];
    for (index, amount) in amounts.iter().indexed() {
        amounts[index] = amount * 2;
    }
    std::io::println(amounts);
}
```

## E0415: code that never runs (warning)

A statement stands behind one that always leaves the block, such as `return`, `break` or a panic, or the arms before an arm of a `match` already take all of its values.

```duck
fn describe(state: .on | .off) -> String {
    match state {
        .on => "on",
        .off => "off",
        .on => "running",
        _ => "unknown",
    }
}

fn main() {
    std::io::println(describe(.on));
    return;
    std::io::println("done");
}
```

Remove it, or move it before the statement that leaves the block. An arm for all values goes last. An arm with a guard (`.on if is_ready`) does not count, because the guard can be false:

```duck
fn describe(state: .on | .off) -> String {
    match state {
        .on => "on",
        .off => "off",
    }
}

fn main() {
    std::io::println(describe(.on));
    std::io::println("done");
}
```

## E0416: unused private item (warning)

Something marked `private` can only be used in its module, and nothing there does.

```duck
private fn double(value: Int) -> Int {
    value * 2
}

fn main() {
    std::io::println(4);
}
```

Remove it, use it, or remove `private` if others should use it. A name that starts with `_` gets no warning.

```duck
private fn double(value: Int) -> Int {
    value * 2
}

fn main() {
    std::io::println(double(2));
}
```

Items without `private` get no warning, because another program or package may use them.

## E0417: attribute that the browser reads differently (warning)

An attribute in quotes is sent as it is written, so braces in it are no expression. `className` and `htmlFor` are names from React, which HTML does not know:

```duck
fn Profile(name: String) -> Html {
    <a className="font-bold" href="/users/{name}">{name}</a>
}
```

Use the names of HTML, and a format string in braces for a value that contains something:

```duck
fn Profile(name: String) -> Html {
    <a class="font-bold" href={f"/users/{name}"}>{name}</a>
}
```

Braces are only reported if they start with the name of a variable that is known here.

## E0418: braces in a text that is no format string (warning)

Only a text with an `f` in front takes values. This prints `Hello {name}`:

```duck
fn greet(name: String) {
    std::io::println("Hello {name}");
}
```

```duck
fn greet(name: String) {
    std::io::println(f"Hello {name}");
}
```

The warning comes for texts that are printed and have the name of a variable in braces.

## E0419: doc comment that documents nothing (warning)

A comment with `///` describes the definition, method or field after it, and the editor shows it there. This one stands in front of a statement:

```duck
fn main() {
    /// Greets everybody.
    std::io::println("Hello");
}
```

Use `//` for a comment about the code:

```duck
fn main() {
    // Greets everybody.
    std::io::println("Hello");
}
```

## E9999: not yet supported

The compiler recognized the construct but does not implement it yet. This code exists so that unfinished features produce a diagnostic instead of a crash. Please check the issue tracker or open an issue with the reported snippet.
