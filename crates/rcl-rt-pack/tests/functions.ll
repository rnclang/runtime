; A test program that calls every standard function of the C interface
; once. Each test stands for a template test whose template calls one
; function. It decodes the arguments from a JSON array, calls the function
; with them, and compares the result with a JSON document. The program
; prints nothing when every result is right.
;
;   template lowered returns string:
;       data: lower("AbC")
;
;   test "lower":
;       template: lowered
;       expect: "abc"
;
; The generic functions sortBy and bind use a record type:
;
;   type Item:
;       key: int
;
; One row of %call holds the function, the type argument of a generic
; function, the types of the arguments (null when each is `any`), the
; arguments as a JSON array, their number, the type of the result (null for
; `any`), and the result as JSON.

%v = type { i64, i64 }
%pos = type { ptr, i64, i64, i64 }
%test = type { i64, ptr, i64, ptr }
%type = type { i64, ptr, ptr, ptr }
%field = type { ptr, i64 }
%record = type { ptr, i64, ptr, i64 }
%member = type { ptr, i64, ptr, i64, ptr, ptr }
%call = type { ptr, ptr, ptr, ptr, i64, i64, ptr, ptr, i64 }

@file = private constant [13 x i8] c"functions.rcl"
@positions = private constant [1 x %pos] [%pos { ptr @file, i64 13, i64 1, i64 1 }]

@type.any = private constant %type { i64 0, ptr null, ptr null, ptr null }
@type.int = private constant %type { i64 3, ptr null, ptr null, ptr null }
@type.bytes = private constant %type { i64 8, ptr null, ptr null, ptr null }

@s.item = private constant [4 x i8] c"Item"
@s.key = private constant [3 x i8] c"key"
@item.fields = private constant [1 x %field] [%field { ptr @s.key, i64 3 }]
@item.record = private constant %record { ptr @s.item, i64 4, ptr @item.fields, i64 1 }
@item.members = private constant [1 x %member] [%member { ptr @type.int, i64 0, ptr null, i64 0, ptr null, ptr null }]
@type.item = private constant %type { i64 11, ptr null, ptr @item.record, ptr @item.members }
@type.items = private constant %type { i64 9, ptr @type.item, ptr null, ptr null }

@types.any = private constant [3 x ptr] [ptr @type.any, ptr @type.any, ptr @type.any]
@types.bytes = private constant [1 x ptr] [ptr @type.bytes]
@types.sortBy = private constant [2 x ptr] [ptr @type.items, ptr @type.any]

; The JSON Pointers /0, /1 and /2 of the arguments, two bytes each.
@pointers = private constant [6 x i8] c"/0/1/2"

define i32 @main(i32 %argc, ptr %argv) {
entry:
  call void @rcl_abi_1()
  %code = call i32 @rcl_run_tests(ptr @positions, i64 1, ptr @tests, i64 63)
  ret i32 %code
}

; Decode the value at a JSON Pointer of a document with a type.
define internal i32 @decode(ptr %ctx, ptr %text, i64 %len, ptr %at, i64 %at_len, ptr %type, ptr %out) {
entry:
  %doc = alloca [2 x %v]
  store [2 x %v] zeroinitializer, ptr %doc
  %pointer = getelementptr inbounds %v, ptr %doc, i64 1
  call void @rcl_v_str(ptr %text, i64 %len, ptr %doc)
  call void @rcl_v_str(ptr %at, i64 %at_len, ptr %pointer)
  %status = call i32 @rcl_fn_json_decode(ptr %ctx, i32 0, ptr %type, ptr %doc, i64 2, ptr %out)
  call void @rcl_v_drop(ptr %doc)
  call void @rcl_v_drop(ptr %pointer)
  ret i32 %status
}

; Make the call of a row and write whether its result equals the expected
; one. A failed decoding or call returns its status.
define internal i32 @check(ptr %ctx, ptr %row, ptr %out) {
entry:
  %args = alloca [3 x %v]
  store [3 x %v] zeroinitializer, ptr %args
  %got = alloca %v
  store %v zeroinitializer, ptr %got
  %want = alloca %v
  store %v zeroinitializer, ptr %want
  %fn.at = getelementptr inbounds %call, ptr %row, i64 0, i32 0
  %fn = load ptr, ptr %fn.at
  %target.at = getelementptr inbounds %call, ptr %row, i64 0, i32 1
  %target = load ptr, ptr %target.at
  %types.at = getelementptr inbounds %call, ptr %row, i64 0, i32 2
  %types.row = load ptr, ptr %types.at
  %untyped = icmp eq ptr %types.row, null
  %types = select i1 %untyped, ptr @types.any, ptr %types.row
  %text.at = getelementptr inbounds %call, ptr %row, i64 0, i32 3
  %text = load ptr, ptr %text.at
  %len.at = getelementptr inbounds %call, ptr %row, i64 0, i32 4
  %len = load i64, ptr %len.at
  %count.at = getelementptr inbounds %call, ptr %row, i64 0, i32 5
  %count = load i64, ptr %count.at
  %result.at = getelementptr inbounds %call, ptr %row, i64 0, i32 6
  %result.row = load ptr, ptr %result.at
  %any = icmp eq ptr %result.row, null
  %result = select i1 %any, ptr @type.any, ptr %result.row
  %expected.at = getelementptr inbounds %call, ptr %row, i64 0, i32 7
  %expected = load ptr, ptr %expected.at
  %expected.len.at = getelementptr inbounds %call, ptr %row, i64 0, i32 8
  %expected.len = load i64, ptr %expected.len.at
  br label %next

next:
  %i = phi i64 [ 0, %entry ], [ %i.next, %argument ]
  %more = icmp ult i64 %i, %count
  br i1 %more, label %argument, label %invoke

argument:
  %slot = getelementptr inbounds %v, ptr %args, i64 %i
  %offset = mul i64 %i, 2
  %pointer = getelementptr inbounds i8, ptr @pointers, i64 %offset
  %type.at = getelementptr inbounds ptr, ptr %types, i64 %i
  %type = load ptr, ptr %type.at
  %decoded = call i32 @decode(ptr %ctx, ptr %text, i64 %len, ptr %pointer, i64 2, ptr %type, ptr %slot)
  %i.next = add i64 %i, 1
  %valid = icmp eq i32 %decoded, 0
  br i1 %valid, label %next, label %done

invoke:
  %status = call i32 %fn(ptr %ctx, i32 0, ptr %target, ptr %args, i64 %count, ptr %got)
  %called = icmp eq i32 %status, 0
  br i1 %called, label %expect, label %done

expect:
  %wanted = call i32 @decode(ptr %ctx, ptr %expected, i64 %expected.len, ptr @pointers, i64 0, ptr %result, ptr %want)
  %ready = icmp eq i32 %wanted, 0
  br i1 %ready, label %compare, label %done

compare:
  call void @rcl_eq(ptr %got, ptr %want, ptr %out)
  br label %done

done:
  %code = phi i32 [ %decoded, %argument ], [ %status, %invoke ], [ %wanted, %expect ], [ 0, %compare ]
  %second = getelementptr inbounds %v, ptr %args, i64 1
  %third = getelementptr inbounds %v, ptr %args, i64 2
  call void @rcl_v_drop(ptr %args)
  call void @rcl_v_drop(ptr %second)
  call void @rcl_v_drop(ptr %third)
  call void @rcl_v_drop(ptr %got)
  call void @rcl_v_drop(ptr %want)
  ret i32 %code
}

@tests = private constant [63 x %test] [
  %test { i64 0, ptr @trim.name, i64 4, ptr @trim.test },
  %test { i64 0, ptr @lower.name, i64 5, ptr @lower.test },
  %test { i64 0, ptr @upper.name, i64 5, ptr @upper.test },
  %test { i64 0, ptr @split.name, i64 5, ptr @split.test },
  %test { i64 0, ptr @join.name, i64 4, ptr @join.test },
  %test { i64 0, ptr @lines.name, i64 5, ptr @lines.test },
  %test { i64 0, ptr @replace.name, i64 7, ptr @replace.test },
  %test { i64 0, ptr @startsWith.name, i64 10, ptr @startsWith.test },
  %test { i64 0, ptr @endsWith.name, i64 8, ptr @endsWith.test },
  %test { i64 0, ptr @contains.name, i64 8, ptr @contains.test },
  %test { i64 0, ptr @regex.matches.name, i64 13, ptr @regex.matches.test },
  %test { i64 0, ptr @regex.find.name, i64 10, ptr @regex.find.test },
  %test { i64 0, ptr @regex.findAll.name, i64 13, ptr @regex.findAll.test },
  %test { i64 0, ptr @regex.replace.name, i64 13, ptr @regex.replace.test },
  %test { i64 0, ptr @regex.split.name, i64 11, ptr @regex.split.test },
  %test { i64 0, ptr @regex.escape.name, i64 12, ptr @regex.escape.test },
  %test { i64 0, ptr @len.name, i64 3, ptr @len.test },
  %test { i64 0, ptr @at.name, i64 2, ptr @at.test },
  %test { i64 0, ptr @first.name, i64 5, ptr @first.test },
  %test { i64 0, ptr @last.name, i64 4, ptr @last.test },
  %test { i64 0, ptr @flatten.name, i64 7, ptr @flatten.test },
  %test { i64 0, ptr @concat.name, i64 6, ptr @concat.test },
  %test { i64 0, ptr @unique.name, i64 6, ptr @unique.test },
  %test { i64 0, ptr @reverse.name, i64 7, ptr @reverse.test },
  %test { i64 0, ptr @take.name, i64 4, ptr @take.test },
  %test { i64 0, ptr @drop.name, i64 4, ptr @drop.test },
  %test { i64 0, ptr @chunk.name, i64 5, ptr @chunk.test },
  %test { i64 0, ptr @keys.name, i64 4, ptr @keys.test },
  %test { i64 0, ptr @values.name, i64 6, ptr @values.test },
  %test { i64 0, ptr @merge.name, i64 5, ptr @merge.test },
  %test { i64 0, ptr @pick.name, i64 4, ptr @pick.test },
  %test { i64 0, ptr @omit.name, i64 4, ptr @omit.test },
  %test { i64 0, ptr @emptyMap.name, i64 8, ptr @emptyMap.test },
  %test { i64 0, ptr @sort.name, i64 4, ptr @sort.test },
  %test { i64 0, ptr @sortBy.name, i64 6, ptr @sortBy.test },
  %test { i64 0, ptr @min.name, i64 3, ptr @min.test },
  %test { i64 0, ptr @max.name, i64 3, ptr @max.test },
  %test { i64 0, ptr @floor.name, i64 5, ptr @floor.test },
  %test { i64 0, ptr @ceil.name, i64 4, ptr @ceil.test },
  %test { i64 0, ptr @round.name, i64 5, ptr @round.test },
  %test { i64 0, ptr @parse.name, i64 5, ptr @parse.test },
  %test { i64 0, ptr @convert.name, i64 7, ptr @convert.test },
  %test { i64 0, ptr @bind.name, i64 4, ptr @bind.test },
  %test { i64 0, ptr @json.name, i64 4, ptr @json.test },
  %test { i64 0, ptr @yaml.name, i64 4, ptr @yaml.test },
  %test { i64 0, ptr @json.decode.name, i64 11, ptr @json.decode.test },
  %test { i64 0, ptr @yaml.decode.name, i64 11, ptr @yaml.decode.test },
  %test { i64 0, ptr @quote.rcl.name, i64 9, ptr @quote.rcl.test },
  %test { i64 0, ptr @quote.sh.name, i64 8, ptr @quote.sh.test },
  %test { i64 0, ptr @escape.html.name, i64 11, ptr @escape.html.test },
  %test { i64 0, ptr @escape.xml.name, i64 10, ptr @escape.xml.test },
  %test { i64 0, ptr @escape.url.name, i64 10, ptr @escape.url.test },
  %test { i64 0, ptr @version.lt.name, i64 10, ptr @version.lt.test },
  %test { i64 0, ptr @version.le.name, i64 10, ptr @version.le.test },
  %test { i64 0, ptr @version.eq.name, i64 10, ptr @version.eq.test },
  %test { i64 0, ptr @version.ge.name, i64 10, ptr @version.ge.test },
  %test { i64 0, ptr @version.gt.name, i64 10, ptr @version.gt.test },
  %test { i64 0, ptr @base64.encode.name, i64 13, ptr @base64.encode.test },
  %test { i64 0, ptr @base64.decode.name, i64 13, ptr @base64.decode.test },
  %test { i64 0, ptr @hex.encode.name, i64 10, ptr @hex.encode.test },
  %test { i64 0, ptr @hex.decode.name, i64 10, ptr @hex.decode.test },
  %test { i64 0, ptr @sha256.name, i64 6, ptr @sha256.test },
  %test { i64 0, ptr @expose.name, i64 6, ptr @expose.test }
]

@trim.name = private constant [4 x i8] c"trim"
@trim.args = private constant [9 x i8] c"[\22 a b \22]"
@trim.want = private constant [5 x i8] c"\22a b\22"
@trim.call = private constant %call { ptr @rcl_fn_trim, ptr null, ptr null, ptr @trim.args, i64 9, i64 1, ptr null, ptr @trim.want, i64 5 }
define internal i32 @trim.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @trim.call, ptr %out)
  ret i32 %status
}

@lower.name = private constant [5 x i8] c"lower"
@lower.args = private constant [7 x i8] c"[\22AbC\22]"
@lower.want = private constant [5 x i8] c"\22abc\22"
@lower.call = private constant %call { ptr @rcl_fn_lower, ptr null, ptr null, ptr @lower.args, i64 7, i64 1, ptr null, ptr @lower.want, i64 5 }
define internal i32 @lower.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @lower.call, ptr %out)
  ret i32 %status
}

@upper.name = private constant [5 x i8] c"upper"
@upper.args = private constant [7 x i8] c"[\22AbC\22]"
@upper.want = private constant [5 x i8] c"\22ABC\22"
@upper.call = private constant %call { ptr @rcl_fn_upper, ptr null, ptr null, ptr @upper.args, i64 7, i64 1, ptr null, ptr @upper.want, i64 5 }
define internal i32 @upper.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @upper.call, ptr %out)
  ret i32 %status
}

@split.name = private constant [5 x i8] c"split"
@split.args = private constant [14 x i8] c"[\22a,b,c\22, \22,\22]"
@split.want = private constant [13 x i8] c"[\22a\22,\22b\22,\22c\22]"
@split.call = private constant %call { ptr @rcl_fn_split, ptr null, ptr null, ptr @split.args, i64 14, i64 2, ptr null, ptr @split.want, i64 13 }
define internal i32 @split.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @split.call, ptr %out)
  ret i32 %status
}

@join.name = private constant [4 x i8] c"join"
@join.args = private constant [17 x i8] c"[[\22x\22, \22y\22], \22/\22]"
@join.want = private constant [5 x i8] c"\22x/y\22"
@join.call = private constant %call { ptr @rcl_fn_join, ptr null, ptr null, ptr @join.args, i64 17, i64 2, ptr null, ptr @join.want, i64 5 }
define internal i32 @join.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @join.call, ptr %out)
  ret i32 %status
}

@lines.name = private constant [5 x i8] c"lines"
@lines.args = private constant [14 x i8] c"[\22one\5Cntwo\5Cn\22]"
@lines.want = private constant [13 x i8] c"[\22one\22,\22two\22]"
@lines.call = private constant %call { ptr @rcl_fn_lines, ptr null, ptr null, ptr @lines.args, i64 14, i64 1, ptr null, ptr @lines.want, i64 13 }
define internal i32 @lines.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @lines.call, ptr %out)
  ret i32 %status
}

@replace.name = private constant [7 x i8] c"replace"
@replace.args = private constant [17 x i8] c"[\22aba\22, \22a\22, \22z\22]"
@replace.want = private constant [5 x i8] c"\22zbz\22"
@replace.call = private constant %call { ptr @rcl_fn_replace, ptr null, ptr null, ptr @replace.args, i64 17, i64 3, ptr null, ptr @replace.want, i64 5 }
define internal i32 @replace.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @replace.call, ptr %out)
  ret i32 %status
}

@startsWith.name = private constant [10 x i8] c"startsWith"
@startsWith.args = private constant [16 x i8] c"[\22banana\22, \22ba\22]"
@startsWith.want = private constant [4 x i8] c"true"
@startsWith.call = private constant %call { ptr @rcl_fn_startsWith, ptr null, ptr null, ptr @startsWith.args, i64 16, i64 2, ptr null, ptr @startsWith.want, i64 4 }
define internal i32 @startsWith.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @startsWith.call, ptr %out)
  ret i32 %status
}

@endsWith.name = private constant [8 x i8] c"endsWith"
@endsWith.args = private constant [16 x i8] c"[\22banana\22, \22na\22]"
@endsWith.want = private constant [4 x i8] c"true"
@endsWith.call = private constant %call { ptr @rcl_fn_endsWith, ptr null, ptr null, ptr @endsWith.args, i64 16, i64 2, ptr null, ptr @endsWith.want, i64 4 }
define internal i32 @endsWith.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @endsWith.call, ptr %out)
  ret i32 %status
}

@contains.name = private constant [8 x i8] c"contains"
@contains.args = private constant [17 x i8] c"[\22banana\22, \22nan\22]"
@contains.want = private constant [4 x i8] c"true"
@contains.call = private constant %call { ptr @rcl_fn_contains, ptr null, ptr null, ptr @contains.args, i64 17, i64 2, ptr null, ptr @contains.want, i64 4 }
define internal i32 @contains.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @contains.call, ptr %out)
  ret i32 %status
}

@regex.matches.name = private constant [13 x i8] c"regex.matches"
@regex.matches.args = private constant [18 x i8] c"[\22banana\22, \22^b.n\22]"
@regex.matches.want = private constant [4 x i8] c"true"
@regex.matches.call = private constant %call { ptr @rcl_fn_regex_matches, ptr null, ptr null, ptr @regex.matches.args, i64 18, i64 2, ptr null, ptr @regex.matches.want, i64 4 }
define internal i32 @regex.matches.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @regex.matches.call, ptr %out)
  ret i32 %status
}

@regex.find.name = private constant [10 x i8] c"regex.find"
@regex.find.args = private constant [17 x i8] c"[\22banana\22, \22a.a\22]"
@regex.find.want = private constant [7 x i8] c"[\22ana\22]"
@regex.find.call = private constant %call { ptr @rcl_fn_regex_find, ptr null, ptr null, ptr @regex.find.args, i64 17, i64 2, ptr null, ptr @regex.find.want, i64 7 }
define internal i32 @regex.find.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @regex.find.call, ptr %out)
  ret i32 %status
}

@regex.findAll.name = private constant [13 x i8] c"regex.findAll"
@regex.findAll.args = private constant [16 x i8] c"[\22banana\22, \22a.\22]"
@regex.findAll.want = private constant [15 x i8] c"[[\22an\22],[\22an\22]]"
@regex.findAll.call = private constant %call { ptr @rcl_fn_regex_findAll, ptr null, ptr null, ptr @regex.findAll.args, i64 16, i64 2, ptr null, ptr @regex.findAll.want, i64 15 }
define internal i32 @regex.findAll.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @regex.findAll.call, ptr %out)
  ret i32 %status
}

@regex.replace.name = private constant [13 x i8] c"regex.replace"
@regex.replace.args = private constant [22 x i8] c"[\22banana\22, \22an\22, \22AN\22]"
@regex.replace.want = private constant [8 x i8] c"\22bANANa\22"
@regex.replace.call = private constant %call { ptr @rcl_fn_regex_replace, ptr null, ptr null, ptr @regex.replace.args, i64 22, i64 3, ptr null, ptr @regex.replace.want, i64 8 }
define internal i32 @regex.replace.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @regex.replace.call, ptr %out)
  ret i32 %status
}

@regex.split.name = private constant [11 x i8] c"regex.split"
@regex.split.args = private constant [20 x i8] c"[\22a1b22c\22, \22[0-9]+\22]"
@regex.split.want = private constant [13 x i8] c"[\22a\22,\22b\22,\22c\22]"
@regex.split.call = private constant %call { ptr @rcl_fn_regex_split, ptr null, ptr null, ptr @regex.split.args, i64 20, i64 2, ptr null, ptr @regex.split.want, i64 13 }
define internal i32 @regex.split.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @regex.split.call, ptr %out)
  ret i32 %status
}

@regex.escape.name = private constant [12 x i8] c"regex.escape"
@regex.escape.args = private constant [8 x i8] c"[\22a.b*\22]"
@regex.escape.want = private constant [10 x i8] c"\22a\5C\5C.b\5C\5C*\22"
@regex.escape.call = private constant %call { ptr @rcl_fn_regex_escape, ptr null, ptr null, ptr @regex.escape.args, i64 8, i64 1, ptr null, ptr @regex.escape.want, i64 10 }
define internal i32 @regex.escape.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @regex.escape.call, ptr %out)
  ret i32 %status
}

@len.name = private constant [3 x i8] c"len"
@len.args = private constant [11 x i8] c"[[1, 2, 3]]"
@len.want = private constant [1 x i8] c"3"
@len.call = private constant %call { ptr @rcl_fn_len, ptr null, ptr null, ptr @len.args, i64 11, i64 1, ptr null, ptr @len.want, i64 1 }
define internal i32 @len.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @len.call, ptr %out)
  ret i32 %status
}

@at.name = private constant [2 x i8] c"at"
@at.args = private constant [14 x i8] c"[[5, 6, 7], 1]"
@at.want = private constant [1 x i8] c"6"
@at.call = private constant %call { ptr @rcl_fn_at, ptr null, ptr null, ptr @at.args, i64 14, i64 2, ptr null, ptr @at.want, i64 1 }
define internal i32 @at.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @at.call, ptr %out)
  ret i32 %status
}

@first.name = private constant [5 x i8] c"first"
@first.args = private constant [8 x i8] c"[[5, 6]]"
@first.want = private constant [1 x i8] c"5"
@first.call = private constant %call { ptr @rcl_fn_first, ptr null, ptr null, ptr @first.args, i64 8, i64 1, ptr null, ptr @first.want, i64 1 }
define internal i32 @first.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @first.call, ptr %out)
  ret i32 %status
}

@last.name = private constant [4 x i8] c"last"
@last.args = private constant [8 x i8] c"[[5, 6]]"
@last.want = private constant [1 x i8] c"6"
@last.call = private constant %call { ptr @rcl_fn_last, ptr null, ptr null, ptr @last.args, i64 8, i64 1, ptr null, ptr @last.want, i64 1 }
define internal i32 @last.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @last.call, ptr %out)
  ret i32 %status
}

@flatten.name = private constant [7 x i8] c"flatten"
@flatten.args = private constant [15 x i8] c"[[[1], [2, 3]]]"
@flatten.want = private constant [7 x i8] c"[1,2,3]"
@flatten.call = private constant %call { ptr @rcl_fn_flatten, ptr null, ptr null, ptr @flatten.args, i64 15, i64 1, ptr null, ptr @flatten.want, i64 7 }
define internal i32 @flatten.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @flatten.call, ptr %out)
  ret i32 %status
}

@concat.name = private constant [6 x i8] c"concat"
@concat.args = private constant [15 x i8] c"[[1], [2], [3]]"
@concat.want = private constant [7 x i8] c"[1,2,3]"
@concat.call = private constant %call { ptr @rcl_fn_concat, ptr null, ptr null, ptr @concat.args, i64 15, i64 3, ptr null, ptr @concat.want, i64 7 }
define internal i32 @concat.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @concat.call, ptr %out)
  ret i32 %status
}

@unique.name = private constant [6 x i8] c"unique"
@unique.args = private constant [11 x i8] c"[[2, 1, 2]]"
@unique.want = private constant [5 x i8] c"[2,1]"
@unique.call = private constant %call { ptr @rcl_fn_unique, ptr null, ptr null, ptr @unique.args, i64 11, i64 1, ptr null, ptr @unique.want, i64 5 }
define internal i32 @unique.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @unique.call, ptr %out)
  ret i32 %status
}

@reverse.name = private constant [7 x i8] c"reverse"
@reverse.args = private constant [11 x i8] c"[[1, 2, 3]]"
@reverse.want = private constant [7 x i8] c"[3,2,1]"
@reverse.call = private constant %call { ptr @rcl_fn_reverse, ptr null, ptr null, ptr @reverse.args, i64 11, i64 1, ptr null, ptr @reverse.want, i64 7 }
define internal i32 @reverse.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @reverse.call, ptr %out)
  ret i32 %status
}

@take.name = private constant [4 x i8] c"take"
@take.args = private constant [14 x i8] c"[[1, 2, 3], 2]"
@take.want = private constant [5 x i8] c"[1,2]"
@take.call = private constant %call { ptr @rcl_fn_take, ptr null, ptr null, ptr @take.args, i64 14, i64 2, ptr null, ptr @take.want, i64 5 }
define internal i32 @take.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @take.call, ptr %out)
  ret i32 %status
}

@drop.name = private constant [4 x i8] c"drop"
@drop.args = private constant [14 x i8] c"[[1, 2, 3], 2]"
@drop.want = private constant [3 x i8] c"[3]"
@drop.call = private constant %call { ptr @rcl_fn_drop, ptr null, ptr null, ptr @drop.args, i64 14, i64 2, ptr null, ptr @drop.want, i64 3 }
define internal i32 @drop.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @drop.call, ptr %out)
  ret i32 %status
}

@chunk.name = private constant [5 x i8] c"chunk"
@chunk.args = private constant [14 x i8] c"[[1, 2, 3], 2]"
@chunk.want = private constant [11 x i8] c"[[1,2],[3]]"
@chunk.call = private constant %call { ptr @rcl_fn_chunk, ptr null, ptr null, ptr @chunk.args, i64 14, i64 2, ptr null, ptr @chunk.want, i64 11 }
define internal i32 @chunk.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @chunk.call, ptr %out)
  ret i32 %status
}

@keys.name = private constant [4 x i8] c"keys"
@keys.args = private constant [18 x i8] c"[{\22b\22: 2, \22a\22: 1}]"
@keys.want = private constant [9 x i8] c"[\22a\22,\22b\22]"
@keys.call = private constant %call { ptr @rcl_fn_keys, ptr null, ptr null, ptr @keys.args, i64 18, i64 1, ptr null, ptr @keys.want, i64 9 }
define internal i32 @keys.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @keys.call, ptr %out)
  ret i32 %status
}

@values.name = private constant [6 x i8] c"values"
@values.args = private constant [18 x i8] c"[{\22b\22: 2, \22a\22: 1}]"
@values.want = private constant [5 x i8] c"[1,2]"
@values.call = private constant %call { ptr @rcl_fn_values, ptr null, ptr null, ptr @values.args, i64 18, i64 1, ptr null, ptr @values.want, i64 5 }
define internal i32 @values.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @values.call, ptr %out)
  ret i32 %status
}

@merge.name = private constant [5 x i8] c"merge"
@merge.args = private constant [28 x i8] c"[{\22a\22: 1, \22b\22: 2}, {\22b\22: 3}]"
@merge.want = private constant [13 x i8] c"{\22a\22:1,\22b\22:3}"
@merge.call = private constant %call { ptr @rcl_fn_merge, ptr null, ptr null, ptr @merge.args, i64 28, i64 2, ptr null, ptr @merge.want, i64 13 }
define internal i32 @merge.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @merge.call, ptr %out)
  ret i32 %status
}

@pick.name = private constant [4 x i8] c"pick"
@pick.args = private constant [25 x i8] c"[{\22a\22: 1, \22b\22: 2}, [\22b\22]]"
@pick.want = private constant [7 x i8] c"{\22b\22:2}"
@pick.call = private constant %call { ptr @rcl_fn_pick, ptr null, ptr null, ptr @pick.args, i64 25, i64 2, ptr null, ptr @pick.want, i64 7 }
define internal i32 @pick.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @pick.call, ptr %out)
  ret i32 %status
}

@omit.name = private constant [4 x i8] c"omit"
@omit.args = private constant [25 x i8] c"[{\22a\22: 1, \22b\22: 2}, [\22b\22]]"
@omit.want = private constant [7 x i8] c"{\22a\22:1}"
@omit.call = private constant %call { ptr @rcl_fn_omit, ptr null, ptr null, ptr @omit.args, i64 25, i64 2, ptr null, ptr @omit.want, i64 7 }
define internal i32 @omit.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @omit.call, ptr %out)
  ret i32 %status
}

@emptyMap.name = private constant [8 x i8] c"emptyMap"
@emptyMap.args = private constant [2 x i8] c"[]"
@emptyMap.want = private constant [2 x i8] c"{}"
@emptyMap.call = private constant %call { ptr @rcl_fn_emptyMap, ptr null, ptr null, ptr @emptyMap.args, i64 2, i64 0, ptr null, ptr @emptyMap.want, i64 2 }
define internal i32 @emptyMap.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @emptyMap.call, ptr %out)
  ret i32 %status
}

@sort.name = private constant [4 x i8] c"sort"
@sort.args = private constant [11 x i8] c"[[3, 1, 2]]"
@sort.want = private constant [7 x i8] c"[1,2,3]"
@sort.call = private constant %call { ptr @rcl_fn_sort, ptr null, ptr null, ptr @sort.args, i64 11, i64 1, ptr null, ptr @sort.want, i64 7 }
define internal i32 @sort.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @sort.call, ptr %out)
  ret i32 %status
}

@sortBy.name = private constant [6 x i8] c"sortBy"
@sortBy.args = private constant [33 x i8] c"[[{\22key\22: 2}, {\22key\22: 1}], \22key\22]"
@sortBy.want = private constant [21 x i8] c"[{\22key\22:1},{\22key\22:2}]"
@sortBy.call = private constant %call { ptr @rcl_fn_sortBy, ptr @type.item, ptr @types.sortBy, ptr @sortBy.args, i64 33, i64 2, ptr @type.items, ptr @sortBy.want, i64 21 }
define internal i32 @sortBy.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @sortBy.call, ptr %out)
  ret i32 %status
}

@min.name = private constant [3 x i8] c"min"
@min.args = private constant [11 x i8] c"[[3, 1, 2]]"
@min.want = private constant [1 x i8] c"1"
@min.call = private constant %call { ptr @rcl_fn_min, ptr null, ptr null, ptr @min.args, i64 11, i64 1, ptr null, ptr @min.want, i64 1 }
define internal i32 @min.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @min.call, ptr %out)
  ret i32 %status
}

@max.name = private constant [3 x i8] c"max"
@max.args = private constant [9 x i8] c"[3, 7, 5]"
@max.want = private constant [1 x i8] c"7"
@max.call = private constant %call { ptr @rcl_fn_max, ptr null, ptr null, ptr @max.args, i64 9, i64 3, ptr null, ptr @max.want, i64 1 }
define internal i32 @max.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @max.call, ptr %out)
  ret i32 %status
}

@floor.name = private constant [5 x i8] c"floor"
@floor.args = private constant [6 x i8] c"[-1.5]"
@floor.want = private constant [2 x i8] c"-2"
@floor.call = private constant %call { ptr @rcl_fn_floor, ptr null, ptr null, ptr @floor.args, i64 6, i64 1, ptr null, ptr @floor.want, i64 2 }
define internal i32 @floor.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @floor.call, ptr %out)
  ret i32 %status
}

@ceil.name = private constant [4 x i8] c"ceil"
@ceil.args = private constant [6 x i8] c"[-1.5]"
@ceil.want = private constant [2 x i8] c"-1"
@ceil.call = private constant %call { ptr @rcl_fn_ceil, ptr null, ptr null, ptr @ceil.args, i64 6, i64 1, ptr null, ptr @ceil.want, i64 2 }
define internal i32 @ceil.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @ceil.call, ptr %out)
  ret i32 %status
}

@round.name = private constant [5 x i8] c"round"
@round.args = private constant [5 x i8] c"[2.5]"
@round.want = private constant [1 x i8] c"3"
@round.call = private constant %call { ptr @rcl_fn_round, ptr null, ptr null, ptr @round.args, i64 5, i64 1, ptr null, ptr @round.want, i64 1 }
define internal i32 @round.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @round.call, ptr %out)
  ret i32 %status
}

@parse.name = private constant [5 x i8] c"parse"
@parse.args = private constant [6 x i8] c"[\2242\22]"
@parse.want = private constant [2 x i8] c"42"
@parse.call = private constant %call { ptr @rcl_fn_parse, ptr @type.int, ptr null, ptr @parse.args, i64 6, i64 1, ptr null, ptr @parse.want, i64 2 }
define internal i32 @parse.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @parse.call, ptr %out)
  ret i32 %status
}

@convert.name = private constant [7 x i8] c"convert"
@convert.args = private constant [6 x i8] c"[42.0]"
@convert.want = private constant [2 x i8] c"42"
@convert.call = private constant %call { ptr @rcl_fn_convert, ptr @type.int, ptr null, ptr @convert.args, i64 6, i64 1, ptr null, ptr @convert.want, i64 2 }
define internal i32 @convert.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @convert.call, ptr %out)
  ret i32 %status
}

@bind.name = private constant [4 x i8] c"bind"
@bind.args = private constant [12 x i8] c"[{\22key\22: 1}]"
@bind.want = private constant [9 x i8] c"{\22key\22:1}"
@bind.call = private constant %call { ptr @rcl_fn_bind, ptr @type.item, ptr null, ptr @bind.args, i64 12, i64 1, ptr @type.item, ptr @bind.want, i64 9 }
define internal i32 @bind.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @bind.call, ptr %out)
  ret i32 %status
}

@json.name = private constant [4 x i8] c"json"
@json.args = private constant [21 x i8] c"[{\22b\22: 2, \22a\22: 1}, 0]"
@json.want = private constant [19 x i8] c"\22{\5C\22a\5C\22:1,\5C\22b\5C\22:2}\22"
@json.call = private constant %call { ptr @rcl_fn_json, ptr null, ptr null, ptr @json.args, i64 21, i64 2, ptr null, ptr @json.want, i64 19 }
define internal i32 @json.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @json.call, ptr %out)
  ret i32 %status
}

@yaml.name = private constant [4 x i8] c"yaml"
@yaml.args = private constant [10 x i8] c"[{\22a\22: 1}]"
@yaml.want = private constant [8 x i8] c"\22a: 1\5Cn\22"
@yaml.call = private constant %call { ptr @rcl_fn_yaml, ptr null, ptr null, ptr @yaml.args, i64 10, i64 1, ptr null, ptr @yaml.want, i64 8 }
define internal i32 @yaml.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @yaml.call, ptr %out)
  ret i32 %status
}

@json.decode.name = private constant [11 x i8] c"json.decode"
@json.decode.args = private constant [21 x i8] c"[\22{\5C\22a\5C\22: 42}\22, \22/a\22]"
@json.decode.want = private constant [2 x i8] c"42"
@json.decode.call = private constant %call { ptr @rcl_fn_json_decode, ptr @type.int, ptr null, ptr @json.decode.args, i64 21, i64 2, ptr null, ptr @json.decode.want, i64 2 }
define internal i32 @json.decode.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @json.decode.call, ptr %out)
  ret i32 %status
}

@yaml.decode.name = private constant [11 x i8] c"yaml.decode"
@yaml.decode.args = private constant [15 x i8] c"[\22a: 42\22, \22/a\22]"
@yaml.decode.want = private constant [2 x i8] c"42"
@yaml.decode.call = private constant %call { ptr @rcl_fn_yaml_decode, ptr @type.int, ptr null, ptr @yaml.decode.args, i64 15, i64 2, ptr null, ptr @yaml.decode.want, i64 2 }
define internal i32 @yaml.decode.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @yaml.decode.call, ptr %out)
  ret i32 %status
}

@quote.rcl.name = private constant [9 x i8] c"quote.rcl"
@quote.rcl.args = private constant [14 x i8] c"[\22say \5C\22hi\5C\22\22]"
@quote.rcl.want = private constant [20 x i8] c"\22\5C\22say \5C\5C\5C\22hi\5C\5C\5C\22\5C\22\22"
@quote.rcl.call = private constant %call { ptr @rcl_fn_quote_rcl, ptr null, ptr null, ptr @quote.rcl.args, i64 14, i64 1, ptr null, ptr @quote.rcl.want, i64 20 }
define internal i32 @quote.rcl.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @quote.rcl.call, ptr %out)
  ret i32 %status
}

@quote.sh.name = private constant [8 x i8] c"quote.sh"
@quote.sh.args = private constant [8 x i8] c"[\22it's\22]"
@quote.sh.want = private constant [12 x i8] c"\22'it'\5C\5C''s'\22"
@quote.sh.call = private constant %call { ptr @rcl_fn_quote_sh, ptr null, ptr null, ptr @quote.sh.args, i64 8, i64 1, ptr null, ptr @quote.sh.want, i64 12 }
define internal i32 @quote.sh.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @quote.sh.call, ptr %out)
  ret i32 %status
}

@escape.html.name = private constant [11 x i8] c"escape.html"
@escape.html.args = private constant [19 x i8] c"[\22<a href=\5C\22x\5C\22>&\22]"
@escape.html.want = private constant [35 x i8] c"\22&lt;a href=&quot;x&quot;&gt;&amp;\22"
@escape.html.call = private constant %call { ptr @rcl_fn_escape_html, ptr null, ptr null, ptr @escape.html.args, i64 19, i64 1, ptr null, ptr @escape.html.want, i64 35 }
define internal i32 @escape.html.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @escape.html.call, ptr %out)
  ret i32 %status
}

@escape.xml.name = private constant [10 x i8] c"escape.xml"
@escape.xml.args = private constant [14 x i8] c"[\22<a b='x'>&\22]"
@escape.xml.want = private constant [32 x i8] c"\22&lt;a b=&apos;x&apos;&gt;&amp;\22"
@escape.xml.call = private constant %call { ptr @rcl_fn_escape_xml, ptr null, ptr null, ptr @escape.xml.args, i64 14, i64 1, ptr null, ptr @escape.xml.want, i64 32 }
define internal i32 @escape.xml.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @escape.xml.call, ptr %out)
  ret i32 %status
}

@escape.url.name = private constant [10 x i8] c"escape.url"
@escape.url.args = private constant [9 x i8] c"[\22a b/c\22]"
@escape.url.want = private constant [11 x i8] c"\22a%20b%2Fc\22"
@escape.url.call = private constant %call { ptr @rcl_fn_escape_url, ptr null, ptr null, ptr @escape.url.args, i64 9, i64 1, ptr null, ptr @escape.url.want, i64 11 }
define internal i32 @escape.url.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @escape.url.call, ptr %out)
  ret i32 %status
}

@version.lt.name = private constant [10 x i8] c"version.lt"
@version.lt.args = private constant [15 x i8] c"[\221.2\22, \221.10\22]"
@version.lt.want = private constant [4 x i8] c"true"
@version.lt.call = private constant %call { ptr @rcl_fn_version_lt, ptr null, ptr null, ptr @version.lt.args, i64 15, i64 2, ptr null, ptr @version.lt.want, i64 4 }
define internal i32 @version.lt.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @version.lt.call, ptr %out)
  ret i32 %status
}

@version.le.name = private constant [10 x i8] c"version.le"
@version.le.args = private constant [14 x i8] c"[\221.2\22, \221.2\22]"
@version.le.want = private constant [4 x i8] c"true"
@version.le.call = private constant %call { ptr @rcl_fn_version_le, ptr null, ptr null, ptr @version.le.args, i64 14, i64 2, ptr null, ptr @version.le.want, i64 4 }
define internal i32 @version.le.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @version.le.call, ptr %out)
  ret i32 %status
}

@version.eq.name = private constant [10 x i8] c"version.eq"
@version.eq.args = private constant [14 x i8] c"[\221.2\22, \221.2\22]"
@version.eq.want = private constant [4 x i8] c"true"
@version.eq.call = private constant %call { ptr @rcl_fn_version_eq, ptr null, ptr null, ptr @version.eq.args, i64 14, i64 2, ptr null, ptr @version.eq.want, i64 4 }
define internal i32 @version.eq.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @version.eq.call, ptr %out)
  ret i32 %status
}

@version.ge.name = private constant [10 x i8] c"version.ge"
@version.ge.args = private constant [15 x i8] c"[\221.10\22, \221.2\22]"
@version.ge.want = private constant [4 x i8] c"true"
@version.ge.call = private constant %call { ptr @rcl_fn_version_ge, ptr null, ptr null, ptr @version.ge.args, i64 15, i64 2, ptr null, ptr @version.ge.want, i64 4 }
define internal i32 @version.ge.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @version.ge.call, ptr %out)
  ret i32 %status
}

@version.gt.name = private constant [10 x i8] c"version.gt"
@version.gt.args = private constant [15 x i8] c"[\221.10\22, \221.2\22]"
@version.gt.want = private constant [4 x i8] c"true"
@version.gt.call = private constant %call { ptr @rcl_fn_version_gt, ptr null, ptr null, ptr @version.gt.args, i64 15, i64 2, ptr null, ptr @version.gt.want, i64 4 }
define internal i32 @version.gt.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @version.gt.call, ptr %out)
  ret i32 %status
}

@base64.encode.name = private constant [13 x i8] c"base64.encode"
@base64.encode.args = private constant [8 x i8] c"[\22AP8=\22]"
@base64.encode.want = private constant [6 x i8] c"\22AP8=\22"
@base64.encode.call = private constant %call { ptr @rcl_fn_base64_encode, ptr null, ptr @types.bytes, ptr @base64.encode.args, i64 8, i64 1, ptr null, ptr @base64.encode.want, i64 6 }
define internal i32 @base64.encode.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @base64.encode.call, ptr %out)
  ret i32 %status
}

@base64.decode.name = private constant [13 x i8] c"base64.decode"
@base64.decode.args = private constant [8 x i8] c"[\22AP8=\22]"
@base64.decode.want = private constant [6 x i8] c"\22AP8=\22"
@base64.decode.call = private constant %call { ptr @rcl_fn_base64_decode, ptr null, ptr null, ptr @base64.decode.args, i64 8, i64 1, ptr @type.bytes, ptr @base64.decode.want, i64 6 }
define internal i32 @base64.decode.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @base64.decode.call, ptr %out)
  ret i32 %status
}

@hex.encode.name = private constant [10 x i8] c"hex.encode"
@hex.encode.args = private constant [8 x i8] c"[\22AP8=\22]"
@hex.encode.want = private constant [6 x i8] c"\2200ff\22"
@hex.encode.call = private constant %call { ptr @rcl_fn_hex_encode, ptr null, ptr @types.bytes, ptr @hex.encode.args, i64 8, i64 1, ptr null, ptr @hex.encode.want, i64 6 }
define internal i32 @hex.encode.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @hex.encode.call, ptr %out)
  ret i32 %status
}

@hex.decode.name = private constant [10 x i8] c"hex.decode"
@hex.decode.args = private constant [8 x i8] c"[\2200ff\22]"
@hex.decode.want = private constant [6 x i8] c"\22AP8=\22"
@hex.decode.call = private constant %call { ptr @rcl_fn_hex_decode, ptr null, ptr null, ptr @hex.decode.args, i64 8, i64 1, ptr @type.bytes, ptr @hex.decode.want, i64 6 }
define internal i32 @hex.decode.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @hex.decode.call, ptr %out)
  ret i32 %status
}

@sha256.name = private constant [6 x i8] c"sha256"
@sha256.args = private constant [7 x i8] c"[\22abc\22]"
@sha256.want = private constant [66 x i8] c"\22ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\22"
@sha256.call = private constant %call { ptr @rcl_fn_sha256, ptr null, ptr null, ptr @sha256.args, i64 7, i64 1, ptr null, ptr @sha256.want, i64 66 }
define internal i32 @sha256.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @sha256.call, ptr %out)
  ret i32 %status
}

@expose.name = private constant [6 x i8] c"expose"
@expose.args = private constant [5 x i8] c"[\22x\22]"
@expose.want = private constant [3 x i8] c"\22x\22"
@expose.call = private constant %call { ptr @rcl_fn_expose, ptr null, ptr null, ptr @expose.args, i64 5, i64 1, ptr null, ptr @expose.want, i64 3 }
define internal i32 @expose.test(ptr %ctx, ptr %frame, ptr %out) {
  %status = call i32 @check(ptr %ctx, ptr @expose.call, ptr %out)
  ret i32 %status
}
