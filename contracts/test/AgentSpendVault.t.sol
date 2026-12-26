// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import {Test} from "forge-std/Test.sol";
import {AgentSpendVault} from "../src/AgentSpendVault.sol";
import {Deploy} from "../script/Deploy.s.sol";
import {RevertingRecipient, ReentrantRecipient, ReentrantAgent, ReentrantOwner} from "./Helpers.sol";

contract AgentSpendVaultTest is Test {
    uint256 constant PER_TX = 1 ether;
    uint256 constant DAILY = 3 ether;
    // 2026-01-01 00:00:00 UTC
    uint256 constant MIDNIGHT = 1767225600;

    address owner = makeAddr("owner");
    address agent = makeAddr("agent");
    address payable shop = payable(makeAddr("shop"));
    address payable stranger = payable(makeAddr("stranger"));
    AgentSpendVault vault;
    uint256 nonce;

    function setUp() public {
        vm.warp(MIDNIGHT);
        vault = new AgentSpendVault(owner, agent, PER_TX, DAILY);
        vm.deal(address(vault), 100 ether);
        vm.prank(owner);
        vault.setRecipient(shop, true);
    }

    function _pay(uint256 amount) internal {
        vm.prank(agent);
        vault.pay(shop, amount, bytes32(++nonce));
    }

    function _expect(bytes4 selector) internal {
        vm.expectRevert(abi.encodeWithSelector(selector));
    }

    function _expectDaily(uint256 amount, uint256 remaining) internal {
        vm.expectRevert(abi.encodeWithSelector(AgentSpendVault.DailyLimitExceeded.selector, amount, remaining));
    }

    // constructor

    function test_constructor_setsState() public {
        vm.expectEmit();
        emit AgentSpendVault.AgentSet(agent);
        vm.expectEmit();
        emit AgentSpendVault.LimitsSet(1, 2);
        AgentSpendVault v = new AgentSpendVault(owner, agent, 1, 2);
        assertEq(v.owner(), owner);
        assertEq(v.agent(), agent);
        assertEq(v.perTxLimit(), 1);
        assertEq(v.dailyLimit(), 2);
        assertFalse(v.paused());
        assertFalse(v.isRecipient(agent));
    }

    function test_constructor_rejectsBadAddresses() public {
        _expect(AgentSpendVault.InvalidAddress.selector);
        new AgentSpendVault(address(0), agent, 1, 1);
        _expect(AgentSpendVault.InvalidAddress.selector);
        new AgentSpendVault(owner, address(0), 1, 1);
        _expect(AgentSpendVault.AgentIsOwner.selector);
        new AgentSpendVault(owner, owner, 1, 1);
    }

    // pay

    function test_pay_movesFundsAndEmits() public {
        vm.expectEmit(address(vault));
        emit AgentSpendVault.Paid(shop, 1 ether, "memo");
        assertFalse(vault.isMemoUsed("memo"));
        vm.prank(agent);
        vault.pay(shop, 1 ether, "memo");
        assertTrue(vault.isMemoUsed("memo"));
        assertEq(shop.balance, 1 ether);
        assertEq(address(vault).balance, 99 ether);
        assertEq(vault.remainingToday(), 2 ether);
    }

    function test_pay_onlyAgent() public {
        address[2] memory callers = [owner, stranger];
        for (uint256 i; i < callers.length; i++) {
            _expect(AgentSpendVault.NotAgent.selector);
            vm.prank(callers[i]);
            vault.pay(shop, 1, "ref");
        }
    }

    function test_pay_rejectsUnknownAndRemovedRecipient() public {
        vm.expectRevert(abi.encodeWithSelector(AgentSpendVault.RecipientNotAllowed.selector, stranger));
        vm.prank(agent);
        vault.pay(stranger, 1, "ref");

        vm.prank(owner);
        vault.setRecipient(shop, false);
        vm.expectRevert(abi.encodeWithSelector(AgentSpendVault.RecipientNotAllowed.selector, shop));
        _pay(1);
    }

    function test_pay_rejectsZeroAmount() public {
        _expect(AgentSpendVault.ZeroAmount.selector);
        _pay(0);
    }

    function test_pay_perTxLimit() public {
        vm.expectRevert(abi.encodeWithSelector(AgentSpendVault.PerTxLimitExceeded.selector, PER_TX + 1, PER_TX));
        _pay(PER_TX + 1);
        _pay(PER_TX);
    }

    function test_pay_dailyLimit() public {
        _pay(1 ether);
        _pay(1 ether);
        _pay(0.5 ether);
        _expectDaily(0.5 ether + 1, 0.5 ether);
        _pay(0.5 ether + 1);
        _pay(0.5 ether);
        _expectDaily(1, 0);
        _pay(1);
    }

    function test_pay_insufficientBalance() public {
        vm.deal(address(vault), 0.5 ether);
        vm.expectRevert(abi.encodeWithSelector(AgentSpendVault.InsufficientBalance.selector, 1 ether, 0.5 ether));
        _pay(1 ether);
    }

    function test_pay_revertingRecipientKeepsBudget() public {
        address payable bad = payable(address(new RevertingRecipient()));
        vm.prank(owner);
        vault.setRecipient(bad, true);
        _expect(AgentSpendVault.TransferFailed.selector);
        vm.prank(agent);
        vault.pay(bad, 1 ether, "ref");
        assertEq(vault.remainingToday(), DAILY);
        assertEq(address(vault).balance, 100 ether);
    }

    // memo

    function _expectUsed(bytes32 memo) internal {
        vm.expectRevert(abi.encodeWithSelector(AgentSpendVault.MemoUsed.selector, memo));
    }

    function test_memo_rejectsZero() public {
        _expect(AgentSpendVault.InvalidMemo.selector);
        vm.prank(agent);
        vault.pay(shop, 1, bytes32(0));
        assertFalse(vault.isMemoUsed(bytes32(0)));
    }

    function test_memo_staysUsed() public {
        vm.prank(owner);
        vault.setRecipient(stranger, true);
        vm.prank(agent);
        vault.pay(shop, 1 ether, "bill");

        // Same reference with another recipient and amount is still a duplicate.
        _expectUsed("bill");
        vm.prank(agent);
        vault.pay(stranger, 1, "bill");

        vm.warp(MIDNIGHT + 400 days);
        vm.startPrank(owner);
        vault.pause(true);
        vault.pause(false);
        vault.setLimits(50 ether, 60 ether);
        vault.setAgent(stranger);
        vm.stopPrank();
        _expectUsed("bill");
        vm.prank(stranger);
        vault.pay(shop, 1 ether, "bill");
        assertEq(shop.balance, 1 ether);
    }

    function test_memo_revertedPaymentKeepsItFree() public {
        address payable bad = payable(address(new RevertingRecipient()));
        vm.prank(owner);
        vault.setRecipient(bad, true);
        vm.startPrank(agent);
        _expect(AgentSpendVault.TransferFailed.selector);
        vault.pay(bad, 1 ether, "bill");
        vm.expectRevert(abi.encodeWithSelector(AgentSpendVault.PerTxLimitExceeded.selector, PER_TX + 1, PER_TX));
        vault.pay(shop, PER_TX + 1, "bill");
        assertFalse(vault.isMemoUsed("bill"));
        vault.pay(shop, 1 ether, "bill");
        assertTrue(vault.isMemoUsed("bill"));
    }

    // window

    function test_window_resetsAtUtcMidnight() public {
        vm.warp(MIDNIGHT + 1 days - 1);
        for (uint256 i; i < 3; i++) {
            _pay(1 ether);
        }
        _expectDaily(1, 0);
        _pay(1);

        // The documented edge: two full budgets can go out around midnight.
        vm.warp(MIDNIGHT + 1 days);
        assertEq(vault.remainingToday(), DAILY);
        _pay(1 ether);
        assertEq(vault.remainingToday(), 2 ether);
    }

    function test_window_unusedBudgetDoesNotAccumulate() public {
        vm.warp(MIDNIGHT + 30 days);
        assertEq(vault.remainingToday(), DAILY);
    }

    function test_limits_loweredBelowSpent() public {
        _pay(1 ether);
        _pay(1 ether);
        vm.prank(owner);
        vault.setLimits(PER_TX, 1 ether);
        assertEq(vault.remainingToday(), 0);
        _expectDaily(1, 0);
        _pay(1);
        vm.warp(MIDNIGHT + 1 days);
        assertEq(vault.remainingToday(), 1 ether);
    }

    function test_limits_raisedKeepsSpent() public {
        _pay(1 ether);
        vm.prank(owner);
        vault.setLimits(10 ether, 5 ether);
        assertEq(vault.remainingToday(), 4 ether);
        _expectDaily(4 ether + 1, 4 ether);
        _pay(4 ether + 1);
        _pay(4 ether);
    }

    function test_limits_maxValuesDoNotOverflow() public {
        _pay(1 ether);
        vm.prank(owner);
        vault.setLimits(type(uint256).max, type(uint256).max);
        _expectDaily(type(uint256).max, type(uint256).max - 1 ether);
        _pay(type(uint256).max);
    }

    // reentrancy

    function test_reentrancy_recipientIsNotAgent() public {
        ReentrantRecipient bad = new ReentrantRecipient(vault);
        vm.prank(owner);
        vault.setRecipient(address(bad), true);
        vm.prank(agent);
        vault.pay(payable(address(bad)), 1 ether, "ref");
        assertEq(bad.attempts(), 1);
        assertEq(bad.innerError(), abi.encodeWithSelector(AgentSpendVault.NotAgent.selector));
        assertEq(address(bad).balance, 1 ether);
    }

    function test_reentrancy_agentAsRecipientStopsAtDailyLimit() public {
        ReentrantAgent bad = new ReentrantAgent();
        bad.setVault(vault);
        vm.startPrank(owner);
        vault.setAgent(address(bad));
        vault.setRecipient(address(bad), true);
        vm.stopPrank();

        bad.attack(payable(address(bad)), 1 ether, "first");
        assertEq(bad.payments(), 3);
        assertEq(bad.received(), DAILY);
        assertEq(bad.duplicates(), 0);
        assertEq(bytes4(bad.replayError()), AgentSpendVault.MemoUsed.selector);
        assertEq(vault.remainingToday(), 0);
        assertEq(address(vault).balance, 100 ether - DAILY);
        // Three nested payments succeed; only the fourth, innermost one fails.
        assertEq(
            bad.innerError(), abi.encodeWithSelector(AgentSpendVault.DailyLimitExceeded.selector, 1 ether, uint256(0))
        );
    }

    function test_reentrancy_ownerWithdraw() public {
        ReentrantOwner o = new ReentrantOwner();
        AgentSpendVault v = new AgentSpendVault(address(o), agent, 1, 1);
        o.setVault(v);
        vm.deal(address(v), 3 ether);
        o.drain(1 ether);
        assertEq(o.payouts(), 3);
        assertEq(address(o).balance, 3 ether);
        assertEq(address(v).balance, 0);
    }

    // owner functions

    function test_owner_onlyOwner() public {
        address[2] memory callers = [agent, address(stranger)];
        for (uint256 i; i < callers.length; i++) {
            vm.startPrank(callers[i]);
            _expect(AgentSpendVault.NotOwner.selector);
            vault.setRecipient(stranger, true);
            _expect(AgentSpendVault.NotOwner.selector);
            vault.setLimits(1, 1);
            _expect(AgentSpendVault.NotOwner.selector);
            vault.setAgent(stranger);
            _expect(AgentSpendVault.NotOwner.selector);
            vault.pause(false);
            _expect(AgentSpendVault.NotOwner.selector);
            vault.withdraw(stranger, 1);
            vm.stopPrank();
        }
    }

    function test_setRecipient_eventsAndBadAddresses() public {
        vm.startPrank(owner);
        vm.expectEmit(address(vault));
        emit AgentSpendVault.RecipientSet(stranger, true);
        vault.setRecipient(stranger, true);
        assertTrue(vault.isRecipient(stranger));
        _expect(AgentSpendVault.InvalidAddress.selector);
        vault.setRecipient(address(0), true);
        _expect(AgentSpendVault.InvalidAddress.selector);
        vault.setRecipient(address(vault), true);
    }

    function test_setAgent_rotatesWithoutResettingSpend() public {
        _pay(1 ether);
        vm.expectEmit(address(vault));
        emit AgentSpendVault.AgentSet(stranger);
        vm.prank(owner);
        vault.setAgent(stranger);
        _expect(AgentSpendVault.NotAgent.selector);
        _pay(1);
        assertEq(vault.remainingToday(), 2 ether);
        vm.prank(stranger);
        vault.pay(shop, 1 ether, "ref");
        assertEq(vault.remainingToday(), 1 ether);
    }

    function test_setAgent_zeroRevokesAndOwnerRejected() public {
        vm.startPrank(owner);
        _expect(AgentSpendVault.AgentIsOwner.selector);
        vault.setAgent(owner);
        _expect(AgentSpendVault.InvalidAddress.selector);
        vault.setAgent(address(vault));
        assertEq(vault.agent(), agent);
        vault.setAgent(address(0));
        vm.stopPrank();
        _expect(AgentSpendVault.NotAgent.selector);
        _pay(1);
    }

    function test_pause_blocksPayOnly() public {
        vm.expectEmit(address(vault));
        emit AgentSpendVault.PausedSet(true);
        vm.prank(owner);
        vault.pause(true);
        _expect(AgentSpendVault.IsPaused.selector);
        _pay(1);
        assertEq(vault.remainingToday(), DAILY);

        vm.startPrank(owner);
        vault.setLimits(PER_TX, DAILY);
        vault.setRecipient(stranger, true);
        vault.setAgent(agent);
        vault.withdraw(stranger, 100 ether);
        assertEq(stranger.balance, 100 ether);
        vault.pause(false);
        vm.stopPrank();

        vm.deal(address(this), 1 ether);
        (bool ok,) = address(vault).call{value: 1 ether}("");
        assertTrue(ok);
        _pay(1 ether);
    }

    function test_withdraw_errorsAndEvent() public {
        address payable bad = payable(address(new RevertingRecipient()));
        vm.startPrank(owner);
        _expect(AgentSpendVault.InvalidAddress.selector);
        vault.withdraw(payable(address(0)), 1);
        _expect(AgentSpendVault.InvalidAddress.selector);
        vault.withdraw(payable(address(vault)), 1);
        vm.expectRevert(abi.encodeWithSelector(AgentSpendVault.InsufficientBalance.selector, 101 ether, 100 ether));
        vault.withdraw(stranger, 101 ether);
        _expect(AgentSpendVault.TransferFailed.selector);
        vault.withdraw(bad, 1);
        vm.expectEmit(address(vault));
        emit AgentSpendVault.Withdrawn(stranger, 100 ether);
        vault.withdraw(stranger, 100 ether);
        assertEq(vault.remainingToday(), DAILY);
    }

    // fuzz

    function testFuzz_pay_matchesModel(
        uint256 amount,
        uint256 perTx,
        uint256 daily,
        uint256 balance,
        bool allowed,
        bytes32 memo
    ) public {
        balance = bound(balance, 0, 1e30);
        amount = bound(amount, 0, 2e30);
        perTx = bound(perTx, 0, 2e30);
        daily = bound(daily, 0, 2e30);
        vm.deal(address(vault), balance);
        vm.startPrank(owner);
        vault.setLimits(perTx, daily);
        vault.setRecipient(shop, allowed);
        vm.stopPrank();

        bool expected = memo != 0 && amount != 0 && allowed && amount <= perTx && amount <= daily && amount <= balance;
        vm.prank(agent);
        (bool ok,) = address(vault).call(abi.encodeCall(vault.pay, (shop, amount, memo)));
        assertEq(ok, expected);
        assertEq(vault.isMemoUsed(memo), expected);
        assertEq(shop.balance, expected ? amount : 0);
        assertEq(vault.remainingToday(), expected ? daily - amount : daily);
    }

    function testFuzz_pay_onlyAgent(address caller) public {
        vm.assume(caller != agent);
        _expect(AgentSpendVault.NotAgent.selector);
        vm.prank(caller);
        vault.pay(shop, 1, "ref");
    }

    function testFuzz_window_sameDayShared(uint256 a, uint256 b) public {
        a = bound(a, 0, 10 days);
        b = bound(b, a, 10 days);
        vm.warp(MIDNIGHT + a);
        _pay(1 ether);
        vm.warp(MIDNIGHT + b);
        assertEq(vault.remainingToday(), a / 1 days == b / 1 days ? 2 ether : 3 ether);
    }

    // deploy script

    function test_deployScript() public {
        vm.setEnv("VAULT_OWNER", vm.toString(owner));
        vm.setEnv("VAULT_AGENT", vm.toString(agent));
        vm.setEnv("PER_TX_LIMIT_WEI", "5");
        vm.setEnv("DAILY_LIMIT_WEI", "7");
        Deploy deploy = new Deploy();

        vm.chainId(56);
        vm.expectRevert(abi.encodeWithSelector(Deploy.UnsupportedChain.selector, 56));
        deploy.run();

        vm.chainId(97);
        AgentSpendVault v = deploy.run();
        assertEq(v.owner(), owner);
        assertEq(v.agent(), agent);
        assertEq(v.perTxLimit(), 5);
        assertEq(v.dailyLimit(), 7);
    }
}
